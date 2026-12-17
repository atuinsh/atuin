//! Conversations of the Gemini app, read from a Google Takeout archive of "My Activity" for Gemini
//! Apps. The archive is all that Google offers to export, so the conversations are imported once,
//! for the record, and never captured as they happen.
//!
//! The archive holds one activity per prompt, newest first. An activity has the prompt in its
//! title after "Prompted ", Gemini's responses as HTML, and a link to its conversation. Other
//! activities that link to a conversation, such as feedback, are left out. The archive holds no ids
//! for the prompts or responses, and no title for a conversation. Each message is therefore keyed
//! on its activity's time, which stays the same in every archive, so a later archive imports only
//! the newer prompts.
//!
//! A Canvas is an activity of its own, with no link to a conversation. Gemini makes a Canvas in
//! answer to a prompt, so the Canvas joins the conversation of the latest prompt before it. A
//! Canvas made while another conversation was prompted can therefore join the wrong one.
//!
//! Google writes the folder names and the titles' prefixes in the account's language. Only an
//! archive in English can be read.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use atuin_common::harnesstools::session::pushed::{
    Block, Known, PushedMessage, Source, Title, Version,
};
use eyre::{Result, WrapErr as _, eyre};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;

/// Where the activity file sits in an extracted archive, from the archive's root.
const ACTIVITY_FILE: [&str; 3] = ["My Activity", "Gemini Apps", "My Activity.json"];

/// The start of a conversation's address, which ends with the conversation's id.
const CONVERSATION_URL: &str = "https://gemini.google.com/app/";

const PROMPTED: &str = "Prompted ";
const CANVAS: &str = "Created Gemini Canvas titled ";

/// One conversation, ready to push: its id, and its messages, oldest first.
#[derive(Debug, PartialEq, Eq)]
pub struct Conversation {
    pub id: String,
    pub messages: Vec<PushedMessage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Activity {
    title: String,
    time: Timestamp,
    #[serde(default)]
    details: Option<Vec<Link>>,
    #[serde(default)]
    subtitles: Option<Vec<Subtitle>>,
    #[serde(default)]
    safe_html_item: Option<Vec<SafeHtml>>,
    #[serde(default)]
    attached_files: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct Link {
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Subtitle {
    #[serde(default)]
    name: String,
    /// The file in the archive, for a subtitle that names an attached file.
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SafeHtml {
    html: String,
}

/// The activity file of the archive at `path`: the extracted archive (`Takeout`), a folder inside
/// it on the way to the file, or the file itself.
pub fn activity_file(path: &Path) -> Result<PathBuf> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    (0..ACTIVITY_FILE.len())
        .map(|skip| ACTIVITY_FILE[skip..].iter().collect::<PathBuf>())
        .map(|rest| path.join(rest))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            eyre!(
                "no Gemini activity in {}: expected {}. An archive in another language names it \
                 differently, and only an archive in English can be read.",
                path.display(),
                ACTIVITY_FILE.join("/")
            )
        })
}

/// Read the conversations of the activity file at `path`.
pub fn read(path: &Path) -> Result<Vec<Conversation>> {
    let file = activity_file(path)?;
    let json = fs_err::read_to_string(&file)?;
    let activities: Vec<Activity> =
        serde_json::from_str(&json).wrap_err_with(|| format!("reading {}", file.display()))?;
    conversations(activities)
}

fn conversations(mut activities: Vec<Activity>) -> Result<Vec<Conversation>> {
    activities.sort_by_key(|activity| activity.time);
    let linked = activities.iter().any(|activity| activity.conversation().is_some());
    let mut threads: BTreeMap<String, Thread> = BTreeMap::new();
    let mut standalone = Keys::default();
    let mut latest: Option<String> = None;
    let mut prompts = 0;
    for activity in activities {
        if let Some(id) = activity.conversation() {
            let Some(prompt) = activity.title.strip_prefix(PROMPTED) else {
                continue;
            };
            let thread = threads.entry(id.to_owned()).or_default();
            let key = thread.keys.next(activity.time);
            thread.extend(activity.prompt_messages(&key, prompt, thread.parent())?);
            latest = Some(id.to_owned());
            prompts += 1;
        } else if let Some(title) = activity.title.strip_prefix(CANVAS) {
            let id = latest
                .clone()
                .unwrap_or_else(|| format!("canvas-{}", standalone.next(activity.time)));
            let thread = threads.entry(id).or_default();
            let key = thread.keys.next(activity.time);
            let canvas = activity.canvas_message(&key, title, thread.parent());
            thread.extend([canvas]);
        }
    }
    if linked && prompts == 0 {
        return Err(eyre!(
            "no activity's title starts with \"{PROMPTED}\", so the archive isn't in English. \
             Only an archive in English can be read."
        ));
    }
    Ok(threads
        .into_iter()
        .map(|(id, thread)| Conversation {
            id,
            messages: thread.messages,
        })
        .collect())
}

/// One conversation's messages as they are read, and the keys that they use.
#[derive(Default)]
struct Thread {
    messages: Vec<PushedMessage>,
    keys: Keys,
}

impl Thread {
    fn parent(&self) -> Option<String> {
        self.messages.last().and_then(|m| m.id.clone())
    }

    /// Append `messages`. Each message's time is moved to at least a millisecond after the time of
    /// the message before it, because a thread is shown in order of time. For example, the
    /// responses to two prompts made at the same time still follow their own prompts.
    fn extend(&mut self, messages: impl IntoIterator<Item = PushedMessage>) {
        for mut message in messages {
            let earliest = self
                .messages
                .last()
                .and_then(|m| m.time)
                .map(|time| time + SignedDuration::from_millis(1));
            message.time = message.time.max(earliest);
            self.messages.push(message);
        }
    }
}

/// The keys of one conversation's messages, from their activities' times. The times stay the same
/// in every archive, so the keys do too. An activity whose time another activity of the
/// conversation already has gets a numbered key, in the order that the archive lists them.
#[derive(Default)]
struct Keys(HashSet<String>);

impl Keys {
    fn next(&mut self, time: Timestamp) -> String {
        let base = time.as_nanosecond().to_string();
        let mut key = base.clone();
        for n in 2.. {
            if self.0.insert(key.clone()) {
                break;
            }
            key = format!("{base}.{n}");
        }
        key
    }
}

impl Activity {
    /// The id of the conversation that the activity is part of. An activity that links to more
    /// than one conversation belongs to the first, because the others are copies made later.
    fn conversation(&self) -> Option<&str> {
        self.details
            .iter()
            .flatten()
            .find_map(|link| link.url.as_deref()?.strip_prefix(CONVERSATION_URL))
    }

    fn subtitles(&self) -> &[Subtitle] {
        self.subtitles.as_deref().unwrap_or_default()
    }

    /// The prompt, then each response, each the child of the one before. Every message takes the
    /// activity's time, and [`Thread::extend`] puts them in order.
    fn prompt_messages(
        &self,
        key: &str,
        prompt: &str,
        parent: Option<String>,
    ) -> Result<Vec<PushedMessage>> {
        let attached = self.subtitles().iter().filter_map(|s| {
            s.url.as_ref()?;
            Some(format!("[Attached {}]", s.name.trim_start_matches(['-', ' '])))
        });
        let mut messages = vec![message(
            format!("{key}-prompt"),
            parent,
            "user",
            self.time,
            std::iter::once(prompt.to_owned()).chain(attached).collect(),
        )];

        let mut responses = self
            .safe_html_item
            .iter()
            .flatten()
            .map(|item| htmd::convert(&item.html).wrap_err("converting a response from HTML"))
            .collect::<Result<Vec<_>>>()?;
        responses.retain(|text| !text.trim().is_empty());
        let responses = if responses.is_empty() {
            self.outputs().into_iter().collect()
        } else {
            responses
        };
        for (n, text) in (1..).zip(responses) {
            let parent = messages.last().and_then(|m| m.id.clone());
            messages.push(message(
                format!("{key}-response-{n}"),
                parent,
                "assistant",
                self.time,
                vec![text],
            ));
        }
        Ok(messages)
    }

    /// What the archive says Gemini made for a prompt without a written response. It lists the
    /// notes and the files that the prompt didn't attach. For example, a note says "1 generated
    /// image.".
    fn outputs(&self) -> Option<String> {
        let attached: Vec<&str> =
            self.subtitles().iter().filter_map(|s| s.url.as_deref()).collect();
        let notes = self
            .subtitles()
            .iter()
            .filter(|s| s.url.is_none() && !s.name.is_empty() && !s.name.starts_with("Attached "))
            .map(|s| s.name.clone());
        let files = self
            .attached_files
            .iter()
            .flatten()
            .filter(|file| !attached.contains(&file.as_str()))
            .map(|file| format!("[Generated {file}]"));
        let lines: Vec<String> = notes.chain(files).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// A Canvas titled `title`, as Gemini's message: its title, then its content. A Canvas
    /// without a parent starts a thread of its own, which takes the Canvas's title.
    fn canvas_message(&self, key: &str, title: &str, parent: Option<String>) -> PushedMessage {
        let content: Vec<String> = self.subtitles().iter().map(|s| s.name.clone()).collect();
        let standalone = parent.is_none();
        let mut canvas = message(format!("{key}-canvas"), parent, "assistant", self.time, vec![
            format!("[Canvas: {title}]"),
            content.join("\n\n"),
        ]);
        if standalone {
            canvas.title = Some(Title {
                text: Some(title.to_owned()),
                source: Source::Generated,
            });
        }
        canvas
    }
}

fn message(
    id: String,
    parent: Option<String>,
    role: &str,
    time: Timestamp,
    texts: Vec<String>,
) -> PushedMessage {
    PushedMessage {
        v: Version,
        id: Some(id),
        parent,
        role: role.to_owned(),
        time: Some(time),
        content: texts
            .into_iter()
            .filter(|text| !text.is_empty())
            .map(|text| Block::Known(Known::Text { text }))
            .collect(),
        cwd: None,
        branch: None,
        model: None,
        provider: None,
        turn: None,
        usage: None,
        stop: None,
        title: None,
        parent_session: None,
        parent_kind: None,
    }
}

#[cfg(test)]
mod tests {
    use rstest::{fixture, rstest};
    use serde_json::json;

    use super::*;

    fn texts(message: &PushedMessage) -> Vec<&str> {
        message
            .content
            .iter()
            .map(|block| match block {
                Block::Known(Known::Text { text }) => text.as_str(),
                other => panic!("not text: {other:?}"),
            })
            .collect()
    }

    fn parse(activities: serde_json::Value) -> Vec<Conversation> {
        conversations(serde_json::from_value(activities).unwrap()).unwrap()
    }

    fn prompt(title: &str, time: &str, conversation: &str) -> serde_json::Value {
        json!({
            "title": title,
            "time": time,
            "details": [{"url": format!("{CONVERSATION_URL}{conversation}")}],
            "safeHtmlItem": [{"html": "<p>Sure.</p>"}]
        })
    }

    /// An archive's activities, newest first, as Takeout writes them.
    #[fixture]
    fn archive() -> serde_json::Value {
        json!([
            {
                "header": "Gemini Apps",
                "title": "Prompted and in mpv?",
                "time": "2026-01-02T10:01:00.500Z",
                "details": [{"name": "x", "url": "https://gemini.google.com/app/aaaa"}],
                "safeHtmlItem": [{"html": "<p>Use <code>--af</code>.</p>"}]
            },
            {
                "header": "Gemini Apps",
                "title": "Created Gemini Canvas titled Zedonk",
                "time": "2026-01-02T10:00:20Z",
                "subtitles": [{"name": "A zebra and a donkey."}]
            },
            {
                "header": "Gemini Apps",
                "title": "Cleared previous feedback",
                "time": "2026-01-02T10:00:30Z"
            },
            {
                "header": "Gemini Apps",
                "title": "Gave feedback: Good response",
                "time": "2026-01-02T10:00:40Z",
                "details": [
                    {"name": "From your device"},
                    {"name": "x", "url": "https://gemini.google.com/app/aaaa"}
                ],
                "subtitles": [{"url": "feedback.txt"}]
            },
            {
                "header": "Gemini Apps",
                "title": "Prompted draw a zedonk",
                "time": "2026-01-02T10:00:10Z",
                "details": [{"name": "y", "url": "https://gemini.google.com/app/bbbb"}],
                "subtitles": [{"name": "1 generated image."}],
                "attachedFiles": ["watermarked_img_1.jpg"]
            },
            {
                "header": "Gemini Apps",
                "title": "Prompted How do I downmix 5.1?",
                "time": "2026-01-02T10:00:00Z",
                "details": [
                    {"name": "x", "url": "https://gemini.google.com/app/aaaa"},
                    {"name": "z", "url": "https://gemini.google.com/app/cccc"}
                ],
                "subtitles": [
                    {"name": "Attached 1 file."},
                    {"name": "-  speakers.png", "url": "speakers-12ab.png"}
                ],
                "attachedFiles": ["speakers-12ab.png"],
                "safeHtmlItem": [
                    {"html": "<p>It&#39;s <strong>easy</strong>.</p>"},
                    {"html": "<ul><li>one</li></ul>"}
                ]
            },
            {
                "header": "Gemini Apps",
                "title": "Created Gemini Canvas titled Heat pumps",
                "time": "2025-12-01T09:00:00Z",
                "subtitles": [{"name": "# Heat pumps"}, {"name": "They move heat."}]
            }
        ])
    }

    #[rstest]
    fn prompts_join_their_conversation_in_time_order(archive: serde_json::Value) {
        let conversations = parse(archive);
        let ids: Vec<&str> = conversations.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["aaaa", "bbbb", "canvas-1764579600000000000"]);

        let messages = &conversations[0].messages;
        let shape: Vec<(&str, Option<&str>, &str)> = messages
            .iter()
            .map(|m| (m.id.as_deref().unwrap(), m.parent.as_deref(), m.role.as_str()))
            .collect();
        let first = "1767348000000000000";
        let second = "1767348060500000000";
        assert_eq!(shape, [
            (&*format!("{first}-prompt"), None, "user"),
            (&*format!("{first}-response-1"), Some(&*format!("{first}-prompt")), "assistant"),
            (&*format!("{first}-response-2"), Some(&*format!("{first}-response-1")), "assistant"),
            (&*format!("{second}-prompt"), Some(&*format!("{first}-response-2")), "user"),
            (&*format!("{second}-response-1"), Some(&*format!("{second}-prompt")), "assistant"),
        ]);
        let times: Vec<Timestamp> = messages.iter().map(|m| m.time.unwrap()).collect();
        assert!(times.is_sorted(), "{times:?}");
    }

    #[rstest]
    fn a_prompt_names_its_attachments_and_responses_become_markdown(archive: serde_json::Value) {
        let messages = &parse(archive)[0].messages;
        assert_eq!(texts(&messages[0]), ["How do I downmix 5.1?", "[Attached speakers.png]"]);
        assert_eq!(texts(&messages[1]), ["It's **easy**."]);
        assert_eq!(texts(&messages[2]), ["*   one"]);
    }

    #[rstest]
    fn a_prompt_without_a_written_response_says_what_gemini_made(archive: serde_json::Value) {
        let messages = &parse(archive)[1].messages;
        assert_eq!(texts(&messages[1]), ["1 generated image.\n[Generated watermarked_img_1.jpg]"]);
    }

    #[rstest]
    fn a_canvas_follows_the_latest_prompt_before_it(archive: serde_json::Value) {
        let messages = &parse(archive)[1].messages;
        assert_eq!(messages.len(), 3);
        let canvas = &messages[2];
        assert_eq!(canvas.parent, messages[1].id);
        assert_eq!(texts(canvas), ["[Canvas: Zedonk]", "A zebra and a donkey."]);
        assert_eq!(canvas.title, None, "the conversation keeps its own title");
    }

    #[rstest]
    fn a_canvas_before_every_prompt_is_a_titled_thread_of_its_own(archive: serde_json::Value) {
        let canvas = &parse(archive)[2].messages;
        assert_eq!(canvas.len(), 1);
        assert_eq!(canvas[0].parent, None);
        assert_eq!(texts(&canvas[0]), ["[Canvas: Heat pumps]", "# Heat pumps\n\nThey move heat."]);
        assert_eq!(canvas[0].title.as_ref().unwrap().text.as_deref(), Some("Heat pumps"));
    }

    #[rstest]
    fn an_empty_response_says_what_gemini_made() {
        let mut activity = prompt("Prompted draw it", "2026-01-02T10:00:00Z", "aaaa");
        activity["safeHtmlItem"] = json!([{"html": ""}]);
        activity["attachedFiles"] = json!(["img.jpg"]);
        let messages = &parse(json!([activity]))[0].messages;
        assert_eq!(texts(&messages[1]), ["[Generated img.jpg]"]);
    }

    #[rstest]
    fn activities_at_the_same_time_keep_their_own_messages() {
        let time = "2026-01-02T10:00:00.123Z";
        let messages = &parse(json!([
            prompt("Prompted two", time, "aaaa"),
            prompt("Prompted one", time, "aaaa"),
        ]))[0]
            .messages;
        let ids: Vec<&str> = messages.iter().map(|m| m.id.as_deref().unwrap()).collect();
        let key = "1767348000123000000";
        assert_eq!(ids, [
            format!("{key}-prompt"),
            format!("{key}-response-1"),
            format!("{key}.2-prompt"),
            format!("{key}.2-response-1"),
        ]);
        let times: Vec<Timestamp> = messages.iter().map(|m| m.time.unwrap()).collect();
        assert!(times.is_sorted_by(|a, b| a < b), "each reply follows its own prompt: {times:?}");
    }

    /// A message's key depends only on its own conversation, so an archive that leaves another
    /// conversation out gives the message the same id.
    #[rstest]
    fn a_conversation_keeps_its_keys_without_the_others() {
        let time = "2026-01-02T10:00:00Z";
        let ids = |conversations: &[Conversation]| -> Vec<String> {
            conversations
                .iter()
                .find(|c| c.id == "bbbb")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.id.clone().unwrap())
                .collect()
        };
        let both =
            parse(json!([prompt("Prompted a", time, "aaaa"), prompt("Prompted b", time, "bbbb")]));
        let alone = parse(json!([prompt("Prompted b", time, "bbbb")]));
        assert_eq!(ids(&both), ids(&alone));
    }

    #[rstest]
    fn an_archive_in_another_language_is_refused() {
        let activities = json!([prompt("Prompt gesendet: hallo", "2026-01-02T10:00:00Z", "aaaa")]);
        let err = conversations(serde_json::from_value(activities).unwrap()).unwrap_err();
        assert!(err.to_string().contains("English"), "{err}");
    }

    #[rstest]
    #[case::root("")]
    #[case::activity_folder("My Activity")]
    #[case::gemini_folder("My Activity/Gemini Apps")]
    #[case::file("My Activity/Gemini Apps/My Activity.json")]
    fn the_activity_file_is_found_from_any_folder_on_its_path(#[case] given: &str) {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("My Activity/Gemini Apps/My Activity.json");
        fs_err::create_dir_all(file.parent().unwrap()).unwrap();
        fs_err::write(&file, "[]").unwrap();
        assert_eq!(activity_file(&root.path().join(given)).unwrap(), file);
    }
}
