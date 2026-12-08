//! The commands that the user and the agents ran the most.

use std::fmt;

use atuin_common::num::Grouped;
use atuin_common::string::ellipsis::{Ellipsized, Indicator, Pos};
use atuin_common::string::{EllipsizeExt as _, Measure};

use crate::command::client::wrapped::facts::Facts;
use crate::command::client::wrapped::facts::history::{CommandCount, HistoryFacts};
use crate::command::client::wrapped::player::compose::LINE_ROOM;
use crate::command::client::wrapped::player::prose::{Prose, prose};
use crate::command::client::wrapped::player::script::{
    Columns, Cue, Ending, ItemId, ListColumn, ListItem, ListPart, Scene, Step,
};
use crate::command::client::wrapped::player::timing::{
    BEAT_SHORT, COUNTDOWN_WAIT, LIST_GAP, LIST_ITEM,
};
use crate::command::client::wrapped::verdict::Verdicts;

/// The most commands that a list shows, which keeps each rank to one digit.
const SHOWN: usize = 5;
/// The columns that a rank such as `1. ` takes up.
const RANK_WIDTH: usize = 3;
/// The fewest blank columns between a command and its count.
const COUNT_GAP: usize = 2;

/// A titled ranking of commands, which shows as a list if it has any commands.
struct Ranking<'a> {
    title: Prose,
    top: &'a [CommandCount],
}

/// The user's most-run command as the list of the scene shows it.
pub struct TopCommand<'a> {
    /// The command, cut with `…` if it's too wide.
    pub command: Ellipsized<'a>,
    pub count: u64,
}

/// The scene that lists the most-run commands, or `None` if there aren't any.
///
/// The user's list and the agents' list stand side by side, and a side without any commands
/// leaves its list out. The lists count down to each side's most-run command.
pub fn scene(facts: &Facts, _verdicts: &Verdicts) -> Option<Scene> {
    let history = &facts.history;
    let rankings = [
        Ranking {
            title: prose!("*You*"),
            top: &history.user.top,
        },
        Ranking {
            title: prose!("*Your agents*"),
            top: &history.agent.top,
        },
    ];
    let count = lists(history);
    if count == 0 {
        return None;
    }
    let room = list_room(count);
    let lists: Vec<ListColumn> = rankings
        .into_iter()
        .filter(|ranking| !ranking.top.is_empty())
        .map(|ranking| ListColumn {
            title: ranking.title,
            items: items(ranking.top, room),
        })
        .collect();
    let cues = countdown(&lists);
    Some(Scene {
        name: "top commands",
        steps: vec![
            Step::Heading(prose!("Top commands")),
            Step::Subtitle(subtitle(facts)),
            Step::Blank,
            Step::Columns(Columns { lists, cues }),
        ],
        ending: Ending::WaitForKey,
    })
}

/// The subtitle, which names the agents' commands if only the agents' list shows.
fn subtitle(facts: &Facts) -> Prose {
    if facts.history.user.top.is_empty() {
        prose!("|Your agents' most-run commands of {year}||", year = facts.year.year)
    } else {
        prose!("|Your most-run commands of {year}||", year = facts.year.year)
    }
}

/// The cues that reveal `lists` as a countdown.
///
/// The titles type, and then the ranks appear row by row from the top, side by side. Then the
/// entries type from the bottom row up to the top one. The entries of a row type together at an
/// even pace. The first row starts [`COUNTDOWN_WAIT`] after the ranks, and each later row starts a
/// short beat after the one before.
fn countdown(lists: &[ListColumn]) -> Vec<Cue> {
    let mut cues = Vec::new();
    for list in 0..lists.len() {
        cues.extend([Cue::Type(ListPart::Title { list }), Cue::Pause(BEAT_SHORT)]);
    }
    let rows = lists.iter().map(|list| list.items.len()).max().unwrap_or(0);
    for index in 0..rows {
        if index > 0 {
            cues.push(Cue::Pause(LIST_ITEM));
        }
        cues.extend(row(lists, index).map(|item| Cue::Show(ListPart::Label(item))));
    }
    for index in (0..rows).rev() {
        let first = index + 1 == rows;
        cues.push(Cue::Pause(if first {
            COUNTDOWN_WAIT
        } else {
            BEAT_SHORT
        }));
        cues.push(Cue::TypeRow(index));
    }
    cues
}

/// The items on the `index`-th row of `lists`, in the order of the lists. A list without an item
/// on that row leaves it out.
fn row(lists: &[ListColumn], index: usize) -> impl Iterator<Item = ItemId> {
    let reaching = (0..).zip(lists).filter(move |(_, list)| index < list.items.len());
    reaching.map(move |(list, _)| ItemId { list, item: index })
}

/// The user's most-run command, cut where the user's list cuts it, and to at most `room` columns,
/// or `None` if the user didn't run any commands.
pub fn user_top(facts: &Facts, room: usize) -> Option<TopCommand<'_>> {
    let history = &facts.history;
    let top = shown(&history.user.top);
    let first = top.first()?;
    let name_room = name_room(top, list_room(lists(history)));
    Some(TopCommand {
        command: cut(first, name_room.min(room)),
        count: first.count,
    })
}

/// How many lists the scene shows side by side: one for each of the user and the agents that ran
/// any commands.
fn lists(history: &HistoryFacts) -> u16 {
    let lists = [&history.user.top, &history.agent.top].into_iter().filter(|top| !top.is_empty());
    u16::try_from(lists.count()).unwrap_or(u16::MAX)
}

/// The columns that each of `lists` lists side by side can take up on every screen that the film
/// plays on.
fn list_room(lists: u16) -> u16 {
    let gaps = LIST_GAP.saturating_mul(lists.saturating_sub(1));
    LINE_ROOM.saturating_sub(gaps) / lists.max(1)
}

/// The first [`SHOWN`] commands of `top` as ranked items at most `room` columns wide, with the
/// commands lined up on the left and the counts lined up on the right.
///
/// A command that is too long for the room is cut with `…`, so that its count still shows.
fn items(top: &[CommandCount], room: u16) -> Vec<ListItem> {
    let top = shown(top);
    let count_width = count_width(top);
    let name_room = name_room(top, room);
    let name_width = top.iter().map(|entry| cut(entry, name_room).width()).max();
    let name_width = name_width.unwrap_or(0);
    let ranked = (1..).zip(top).map(|(position, entry)| {
        let shown = cut(entry, name_room);
        let counted = Grouped(entry.count);
        let padding = name_width - shown.width() + COUNT_GAP + count_width - counted.width();
        ListItem {
            label: prose!("~{rank}.~ ", rank = position),
            entry: prose!(
                "`{command}`{gap}**{count}**",
                command = shown,
                gap = fmt::from_fn(move |f| write!(f, "{:padding$}", "")),
                count = counted,
            ),
        }
    });
    ranked.collect()
}

/// The commands of `top` that a list shows.
fn shown(top: &[CommandCount]) -> &[CommandCount] {
    &top[..top.len().min(SHOWN)]
}

/// The columns that the widest count of `top` takes up.
fn count_width(top: &[CommandCount]) -> usize {
    top.iter().map(|entry| Grouped(entry.count).width()).max().unwrap_or(0)
}

/// The columns that the commands of `top` can take up in a list `room` columns wide.
fn name_room(top: &[CommandCount], room: u16) -> usize {
    usize::from(room).saturating_sub(RANK_WIDTH + COUNT_GAP + count_width(top))
}

/// The command of `entry`, cut with `…` if it's wider than `room` columns.
fn cut(entry: &CommandCount, room: usize) -> Ellipsized<'_> {
    entry.command.ellipsize(Measure::Columns(room), Pos::End, Indicator::UNICODE)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use ratatui::buffer::Buffer;
    use ratatui::layout::{Position, Rect};
    use ratatui::style::Modifier;
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::demo::DemoProfile;
    use crate::command::client::wrapped::facts::history::{AuthorStats, CommandCount};
    use crate::command::client::wrapped::period::WrappedYear;
    use crate::command::client::wrapped::player::compose::{
        Composition, LINE_ROOM, Playhead, TimedCell, TypingRun, compose,
    };
    use crate::command::client::wrapped::player::draw::draw_composition;
    use crate::command::client::wrapped::player::palette::{ColorDepth, Palette};
    use crate::command::client::wrapped::player::playback::{Input, Player};
    use crate::command::client::wrapped::player::prose::{Piece, Role};
    use crate::command::client::wrapped::player::script::{Ending, ListColumn, Step};
    use crate::command::client::wrapped::player::timing::{
        BEAT_SHORT, CHAR, COUNTDOWN_WAIT, LIST_GAP, LIST_ITEM,
    };

    /// The time between the frames in which the tests look at the screen, which is shorter than
    /// the time to type a grapheme.
    const FRAME: Duration = Duration::from_millis(5);
    /// Longer than the scene takes to play.
    const LONG: Duration = Duration::from_secs(60);

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    /// The smallest screen that the film plays on.
    #[fixture]
    fn area() -> Rect {
        Rect::new(0, 0, 80, 24)
    }

    fn counted(command: &str, count: u64) -> CommandCount {
        CommandCount {
            command: command.to_owned(),
            count,
        }
    }

    /// `count` commands named after `prefix`, the most-run first.
    fn many(prefix: &str, count: u64) -> Vec<CommandCount> {
        (1..=count).map(|rank| counted(&format!("{prefix}{rank}"), 1_000 - rank)).collect()
    }

    /// The scene for the top commands of the user and of the agents.
    fn scene_of(
        user: Vec<CommandCount>,
        agent: Vec<CommandCount>,
        year: WrappedYear,
    ) -> Option<Scene> {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.user.top = user;
        facts.history.agent.top = agent;
        scene(&facts, &Verdicts::of(&facts))
    }

    fn columns(scene: &Scene) -> &[ListColumn] {
        let mut lists = scene.steps.iter().filter_map(|step| match step {
            Step::Columns(columns) => Some(columns.lists.as_slice()),
            _ => None,
        });
        lists.next().expect("the scene shows the lists")
    }

    fn titles(columns: &[ListColumn]) -> Vec<String> {
        columns.iter().map(|column| column.title.to_string()).collect()
    }

    /// The text of each item of the list, with its parts side by side.
    fn items(column: &ListColumn) -> Vec<String> {
        let item = |item: &ListItem| item.parts().map(ToString::to_string).concat();
        column.items.iter().map(item).collect()
    }

    /// The subtitle names the agents' commands if only the agents' list shows.
    #[rstest]
    #[case::both(many("u", 5), many("a", 5), "Your most-run commands of 2026")]
    #[case::user_only(many("u", 5), Vec::new(), "Your most-run commands of 2026")]
    #[case::agents_only(Vec::new(), many("a", 5), "Your agents' most-run commands of 2026")]
    fn top_commands_prose(
        year: WrappedYear,
        #[case] user: Vec<CommandCount>,
        #[case] agent: Vec<CommandCount>,
        #[case] subtitle: &str,
    ) {
        let scene = scene_of(user, agent, year).expect("there are commands");

        let texts: Vec<String> = scene
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Heading(prose) | Step::Subtitle(prose) | Step::Line(prose) => {
                    Some(prose.to_string())
                }
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["Top commands", subtitle]);
        assert!(matches!(scene.steps.last(), Some(Step::Columns(_))));
        assert_eq!(scene.ending, Ending::WaitForKey);
    }

    #[rstest]
    fn top_columns_have_five(year: WrappedYear) {
        let scene = scene_of(many("u", 7), many("a", 7), year).expect("there are commands");
        let columns = columns(&scene);

        assert_eq!(titles(columns), ["You", "Your agents"]);
        for (column, prefix) in columns.iter().zip(["u", "a"]) {
            let items = items(column);
            assert_eq!(items.len(), 5, "{items:#?}");
            assert!(items[0].starts_with(&format!("1. {prefix}1 ")), "{items:#?}");
            assert!(items[4].starts_with(&format!("5. {prefix}5 ")), "{items:#?}");
        }
    }

    /// The names line up on the left, and the counts line up on the right.
    #[rstest]
    fn top_items_line_up(year: WrappedYear) {
        let user = vec![
            counted("git", 4_021),
            counted("cargo", 1_100),
            counted("vim", 700),
            counted("ssh", 40),
            counted("docker", 9),
        ];
        let scene = scene_of(user, Vec::new(), year).expect("there are commands");

        assert_eq!(items(&columns(&scene)[0]), [
            "1. git     4,021",
            "2. cargo   1,100",
            "3. vim       700",
            "4. ssh        40",
            "5. docker      9",
        ]);
    }

    #[rstest]
    fn top_item_roles(year: WrappedYear) {
        let scene = scene_of(vec![counted("git", 4_021)], Vec::new(), year).expect("a command");
        let text = |text: &str, role| Piece::Text {
            text: text.to_owned(),
            role,
        };

        let item = &columns(&scene)[0].items[0];
        assert_eq!(item.label.pieces(), [text("1.", Role::Muted), text(" ", Role::Plain)]);
        assert_eq!(item.entry.pieces(), [
            text("git", Role::Code),
            text("  ", Role::Plain),
            text("4,021", Role::Value),
        ]);
    }

    #[rstest]
    #[case::both(many("u", 5), many("a", 5), Some(vec!["You", "Your agents"]))]
    #[case::fewer_than_five(many("u", 2), many("a", 3), Some(vec!["You", "Your agents"]))]
    #[case::no_agent_commands(many("u", 5), Vec::new(), Some(vec!["You"]))]
    #[case::only_agent_commands(Vec::new(), many("a", 5), Some(vec!["Your agents"]))]
    #[case::no_commands(Vec::new(), Vec::new(), None)]
    fn top_columns_cases(
        year: WrappedYear,
        #[case] user: Vec<CommandCount>,
        #[case] agent: Vec<CommandCount>,
        #[case] expected: Option<Vec<&str>>,
    ) {
        let lengths = [user.len(), agent.len()];
        let scene = scene_of(user, agent, year);

        let Some(expected) = expected else {
            assert!(scene.is_none());
            return;
        };
        let scene = scene.expect("there are commands");
        let columns = columns(&scene);
        assert_eq!(titles(columns), expected);
        let shown: Vec<usize> = columns.iter().map(|column| column.items.len()).collect();
        let wanted: Vec<usize> = lengths.into_iter().filter(|&length| length > 0).collect();
        assert_eq!(shown, wanted);
    }

    #[rstest]
    fn no_agent_commands_shows_one_column(year: WrappedYear) {
        let mut facts = DemoProfile::Typical.facts(year);
        facts.history.agent = AuthorStats::default();

        let scene = scene(&facts, &Verdicts::of(&facts)).expect("the user ran commands");
        assert_eq!(titles(columns(&scene)), ["You"]);
    }

    /// A long name is cut so that its count still shows, in the narrow lists side by side and in a
    /// list on its own.
    #[rstest]
    #[case::two_lists("./scripts/deploy-the-whole-thing-to-production.sh".to_owned(), 2)]
    #[case::two_lists_wide("你好世界".repeat(10), 2)]
    #[case::one_list("./scripts/deploy-the-whole-thing-to-production.sh".repeat(2), 1)]
    #[case::one_list_wide("你好世界".repeat(20), 1)]
    fn long_names_are_cut(year: WrappedYear, #[case] long: String, #[case] lists: u16) {
        let user = vec![counted(&long, 123_456), counted("git", 7)];
        let agent = if lists == 2 {
            many("a", 5)
        } else {
            Vec::new()
        };
        let scene = scene_of(user, agent, year).expect("there are commands");

        let room = (LINE_ROOM - LIST_GAP * (lists - 1)) / lists;
        let items = items(&columns(&scene)[0]);
        for item in &items {
            assert!(item.width() <= usize::from(room), "{item:?} is wider than {room}");
        }
        assert!(items[0].contains('…'), "{items:#?}");
        assert!(items[0].ends_with("  123,456"), "{items:#?}");
        assert_eq!(items[0].width(), items[1].width(), "{items:#?}");
    }

    /// A part of the lists, as the viewer sees it. A rank, a command and a count are each named
    /// after the command on their row.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Seen {
        Title(String),
        Rank(String),
        Command(String),
        Count(String),
    }

    fn title(text: &str) -> Seen {
        Seen::Title(text.to_owned())
    }

    fn rank(command: &str) -> Seen {
        Seen::Rank(command.to_owned())
    }

    fn command(command: &str) -> Seen {
        Seen::Command(command.to_owned())
    }

    /// A part of the lists, and when each of its graphemes first showed.
    #[derive(Debug)]
    struct Sighting {
        seen: Seen,
        /// The part's graphemes other than blanks, from left to right.
        graphemes: Vec<SeenGrapheme>,
    }

    #[derive(Debug)]
    struct SeenGrapheme {
        position: Position,
        symbol: String,
        /// When the composition has the grapheme appear, relative to the start of the screen.
        due: Duration,
        /// The time since the screen started when the grapheme first showed.
        at: Option<Duration>,
    }

    impl Sighting {
        /// The parts of the lists on the screen of `composition`, none of which has shown yet.
        ///
        /// The titles sit on the row above the first command. Each row of a list has a rank, a
        /// command and a count, which differ in their roles.
        fn parts(composition: &Composition) -> Vec<Self> {
            let commands = composition.cells.iter().filter(|cell| cell.role == Role::Code);
            let titles_row =
                commands.map(|cell| cell.y).min().expect("the lists show commands") - 1;
            let mut cells: Vec<&TimedCell> =
                composition.cells.iter().filter(|cell| cell.y >= titles_row).collect();
            cells.sort_by_key(|cell| (cell.y, cell.x));

            let mut parts = Vec::new();
            for row in cells.chunk_by(|a, b| a.y == b.y) {
                let runs: Vec<&[&TimedCell]> = row
                    .chunk_by(|a, b| a.x + 1 == b.x && a.role == b.role)
                    .filter(|run| run[0].role != Role::Plain)
                    .collect();
                if row[0].y == titles_row {
                    parts.extend(runs.iter().map(|run| Self::new(Seen::Title(text(run)), run)));
                    continue;
                }
                for item in runs.chunks(3) {
                    let [rank, command, count] = item else {
                        panic!("{item:?} isn't a rank, a command and a count");
                    };
                    let name = text(command);
                    parts.extend([
                        Self::new(Seen::Rank(name.clone()), rank),
                        Self::new(Seen::Command(name.clone()), command),
                        Self::new(Seen::Count(name), count),
                    ]);
                }
            }
            parts
        }

        fn new(seen: Seen, cells: &[&TimedCell]) -> Self {
            let graphemes = cells
                .iter()
                .filter(|cell| !cell.symbol.trim().is_empty())
                .map(|cell| SeenGrapheme {
                    position: Position::new(cell.x, cell.y),
                    symbol: cell.symbol.clone(),
                    due: cell.at,
                    at: None,
                })
                .collect();
            Self { seen, graphemes }
        }

        /// When each grapheme first showed, from left to right.
        fn times(&self) -> impl Iterator<Item = Duration> {
            self.graphemes
                .iter()
                .map(move |grapheme| grapheme.at.unwrap_or_else(|| panic!("{self:?} never showed")))
        }

        /// When the part started to show.
        fn first(&self) -> Duration {
            self.times().min().expect("a part has graphemes")
        }

        /// When the whole part had shown.
        fn last(&self) -> Duration {
            self.times().max().expect("a part has graphemes")
        }

        /// When the composition has the part start to appear, which is exact where the frames
        /// that show it round the time up to a frame.
        fn due(&self) -> Duration {
            let dues = self.graphemes.iter().map(|grapheme| grapheme.due);
            dues.min().expect("a part has graphemes")
        }
    }

    /// The text of the cells, without blanks at either end.
    fn text(cells: &[&TimedCell]) -> String {
        let text: String = cells.iter().map(|cell| cell.symbol.as_str()).collect();
        text.trim().to_owned()
    }

    /// The screen of `composition` as of `playhead`.
    fn screen(composition: &Composition, playhead: &Playhead, area: Rect) -> Buffer {
        let mut buf = Buffer::empty(area);
        draw_composition(composition, playhead, &Palette::new(ColorDepth::TrueColor), &mut buf);
        buf
    }

    /// The rows of text on the screen.
    fn rows(buf: &Buffer) -> Vec<String> {
        let area = buf.area;
        (area.top()..area.bottom())
            .map(|y| (area.left()..area.right()).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    /// The rows of text that the player shows.
    fn shown(player: &Player, area: Rect) -> Vec<String> {
        let view = player.view();
        rows(&screen(view.composition, &view.playhead, area))
    }

    /// Plays `scene` from its start one frame at a time, and hands `look` each frame with the time
    /// since the start, until the scene waits for a key.
    fn watch(scene: Scene, area: Rect, mut look: impl FnMut(Duration, &Buffer)) {
        let mut player = Player::new(vec![scene], area);
        let mut elapsed = Duration::ZERO;
        loop {
            let view = player.view();
            look(elapsed, &screen(view.composition, &view.playhead, area));
            if view.prompt.is_some() {
                break;
            }
            assert!(elapsed < LONG, "the scene never finished");
            player.tick(FRAME);
            elapsed += FRAME;
        }
    }

    /// Plays `scene` from its start one frame at a time, and returns the parts of its lists in the
    /// order in which they started to show. Parts that started on the same frame are in the order
    /// of the screen, from the top down and from left to right.
    fn play(scene: Scene, area: Rect) -> Vec<Sighting> {
        let mut parts = Sighting::parts(&compose(&scene.steps, &[], area));
        watch(scene, area, |elapsed, buf| {
            for grapheme in parts.iter_mut().flat_map(|part| &mut part.graphemes) {
                if grapheme.at.is_none() && buf[grapheme.position].symbol() == grapheme.symbol {
                    grapheme.at = Some(elapsed);
                }
            }
        });
        parts.sort_by_key(Sighting::first);
        parts
    }

    /// The titles, ranks and commands that the sightings saw, in order. A count starts typing
    /// after its command, together with the command of the other list, so the order leaves the
    /// counts out.
    fn seen(sightings: &[Sighting]) -> Vec<Seen> {
        let seen = sightings.iter().map(|sighting| sighting.seen.clone());
        seen.filter(|seen| !matches!(seen, Seen::Count(_))).collect()
    }

    /// The time from `earlier` to `later`.
    fn between(earlier: Duration, later: Duration) -> Duration {
        later.checked_sub(earlier).unwrap_or_else(|| panic!("{later:?} comes before {earlier:?}"))
    }

    fn is_rank(seen: &Seen) -> bool {
        matches!(seen, Seen::Rank(_))
    }

    fn is_command(seen: &Seen) -> bool {
        matches!(seen, Seen::Command(_))
    }

    fn find<'s>(sightings: &'s [Sighting], seen: &Seen) -> &'s Sighting {
        let found = sightings.iter().find(|sighting| sighting.seen == *seen);
        found.unwrap_or_else(|| panic!("{seen:?} isn't on the screen"))
    }

    /// The commands among `sightings`, grouped by the frame on which they started to show.
    fn row_steps(sightings: &[Sighting]) -> Vec<Vec<Seen>> {
        let rows: Vec<&Sighting> = sightings.iter().filter(|s| is_command(&s.seen)).collect();
        let steps = rows.chunk_by(|a, b| a.first() == b.first());
        steps.map(|step| step.iter().map(|row| row.seen.clone()).collect()).collect()
    }

    /// The commands that each of `steps` names, separated by spaces.
    fn named_steps(steps: &[&str]) -> Vec<Vec<Seen>> {
        steps.iter().map(|step| step.split(' ').map(command).collect()).collect()
    }

    /// The parts in the order of a countdown: the titles, the ranks in the order given, and then
    /// the commands in the order given.
    fn countdown(titles: &[&str], ranks: &[&str], commands: &[&str]) -> Vec<Seen> {
        let titles = titles.iter().map(|text| title(text));
        let ranks = ranks.iter().map(|name| rank(name));
        let rows = commands.iter().map(|name| command(name));
        titles.chain(ranks).chain(rows).collect()
    }

    #[rstest]
    fn top_commands_reveal_order(year: WrappedYear, area: Rect) {
        let scene = scene_of(many("u", 5), many("a", 5), year).expect("there are commands");

        let sightings = play(scene, area);
        let expected = countdown(
            &["You", "Your agents"],
            &["u1", "a1", "u2", "a2", "u3", "a3", "u4", "a4", "u5", "a5"],
            &["u5", "a5", "u4", "a4", "u3", "a3", "u2", "a2", "u1", "a1"],
        );
        assert_eq!(seen(&sightings), expected);
    }

    /// The ranks appear whole, and all of them have appeared before the first command.
    #[rstest]
    fn ranks_appear_before_any_command(year: WrappedYear, area: Rect) {
        let scene = scene_of(many("u", 5), many("a", 5), year).expect("there are commands");

        let sightings = play(scene, area);
        let ranks: Vec<&Sighting> = sightings.iter().filter(|s| is_rank(&s.seen)).collect();
        let commands = sightings.iter().filter(|sighting| is_command(&sighting.seen));
        let first_command = commands.map(Sighting::first).min().expect("there are commands");
        assert_eq!(ranks.len(), 10);
        for rank in &ranks {
            assert_eq!(rank.first(), rank.last(), "{rank:?} appears whole");
            assert!(rank.last() < first_command, "{rank:?} comes after {first_command:?}");
        }
    }

    /// The ranks on a row appear together, and the rows appear from the top down at the cadence
    /// of list items. `per_row` is how many ranks each row has.
    #[rstest]
    #[case::even(many("u", 5), many("a", 5), &[2, 2, 2, 2, 2])]
    #[case::uneven(many("u", 2), many("a", 4), &[2, 2, 1, 1])]
    #[case::only_the_user(many("u", 5), Vec::new(), &[1, 1, 1, 1, 1])]
    #[case::only_the_agents(Vec::new(), many("a", 3), &[1, 1, 1])]
    fn ranks_appear_side_by_side(
        year: WrappedYear,
        area: Rect,
        #[case] user: Vec<CommandCount>,
        #[case] agent: Vec<CommandCount>,
        #[case] per_row: &[usize],
    ) {
        let scene = scene_of(user, agent, year).expect("there are commands");

        let sightings = play(scene, area);
        let ranks: Vec<&Sighting> = sightings.iter().filter(|s| is_rank(&s.seen)).collect();
        let rows: Vec<&[&Sighting]> = ranks.chunk_by(|a, b| a.first() == b.first()).collect();
        let row_of = |rank: &Sighting| rank.graphemes[0].position.y;
        assert_eq!(rows.iter().map(|row| row.len()).collect::<Vec<_>>(), per_row, "{rows:#?}");
        for row in &rows {
            assert!(row.iter().all(|rank| row_of(rank) == row_of(row[0])), "{row:#?}");
        }
        for pair in rows.windows(2) {
            assert_eq!(row_of(pair[1][0]), row_of(pair[0][0]) + 1, "{pair:#?}");
            let cadence = between(pair[0][0].first(), pair[1][0].first());
            assert!(cadence.abs_diff(LIST_ITEM) < FRAME, "{pair:#?}");
        }
    }

    /// The rows of both lists at each rank appear together, from the last rank up to the first.
    /// Each of `steps` names the commands that appear together, separated by spaces.
    #[rstest]
    #[case::even(many("u", 5), many("a", 5), &["u5 a5", "u4 a4", "u3 a3", "u2 a2", "u1 a1"])]
    #[case::fewer_agent_commands(many("u", 5), many("a", 2), &["u5", "u4", "u3", "u2 a2", "u1 a1"])]
    #[case::fewer_user_commands(many("u", 2), many("a", 4), &["a4", "a3", "u2 a2", "u1 a1"])]
    #[case::only_the_user(many("u", 3), Vec::new(), &["u3", "u2", "u1"])]
    #[case::only_the_agents(Vec::new(), many("a", 3), &["a3", "a2", "a1"])]
    fn rows_appear_in_pairs(
        year: WrappedYear,
        area: Rect,
        #[case] user: Vec<CommandCount>,
        #[case] agent: Vec<CommandCount>,
        #[case] steps: &[&str],
    ) {
        let scene = scene_of(user, agent, year).expect("there are commands");

        assert_eq!(row_steps(&play(scene, area)), named_steps(steps));
    }

    /// The first pair of rows follows the last rank by `COUNTDOWN_WAIT`, and every pair follows the
    /// pair before it by a short beat, up to rank 1.
    #[rstest]
    #[case::both_lists(many("u", 5), many("a", 5))]
    #[case::uneven(many("u", 5), many("a", 2))]
    #[case::one_list(many("u", 5), Vec::new())]
    fn pauses_between_rows_are_constant(
        year: WrappedYear,
        area: Rect,
        #[case] user: Vec<CommandCount>,
        #[case] agent: Vec<CommandCount>,
    ) {
        let scene = scene_of(user, agent, year).expect("there are commands");

        let parts = Sighting::parts(&compose(&scene.steps, &[], area));
        let ranks = parts.iter().filter(|part| is_rank(&part.seen));
        let last_rank = ranks.map(Sighting::due).max().expect("there are ranks");
        // The entries of a row start typing together and the row ends with its longest entry,
        // and the first grapheme of a row appears one `CHAR` after the row starts.
        let mut rows: Vec<(u16, Duration, Duration)> = Vec::new();
        for part in parts.iter().filter(|part| !is_rank(&part.seen) && part.graphemes.len() > 1) {
            let y = part.graphemes[0].position.y;
            let ends = part.graphemes.iter().map(|grapheme| grapheme.due).max().unwrap();
            if let Some(row) = rows.iter_mut().find(|row| row.0 == y) {
                row.1 = row.1.min(part.due());
                row.2 = row.2.max(ends);
            } else {
                rows.push((y, part.due(), ends));
            }
        }
        rows.retain(|row| row.0 > parts[0].graphemes[0].position.y);
        rows.sort_by_key(|row| std::cmp::Reverse(row.0));
        let mut previous_end = last_rank;
        let mut wanted = COUNTDOWN_WAIT;
        for &(_, first, end) in &rows {
            let gap = between(previous_end, first.checked_sub(CHAR).unwrap());
            assert_eq!(gap, wanted, "{rows:?}");
            wanted = BEAT_SHORT;
            previous_end = end;
        }
    }

    /// The entries of a row type at the same moments, one grapheme per `CHAR` including the
    /// spaces and the padding, so that after `k` times `CHAR` each entry shows `k` graphemes and
    /// has a cursor after them. The cursor leaves an entry once it is complete.
    #[rstest]
    #[case::same_length(vec![counted("git status", 40)], vec![counted("ls -la ok", 7)])]
    #[case::different_lengths(
        vec![counted("cargo build --release", 40), counted("git", 7)],
        vec![counted("ls", 3), counted("a b c", 2)]
    )]
    fn entries_type_in_step_at_an_even_pace(
        year: WrappedYear,
        area: Rect,
        #[case] user: Vec<CommandCount>,
        #[case] agent: Vec<CommandCount>,
    ) {
        let scene = scene_of(user, agent, year).expect("there are commands");
        let composition = compose(&scene.steps, &[], area);
        let complete = screen(&composition, &Playhead::COMPLETE, area);
        let last_row = composition.typing_runs.iter().map(|run| run.rect.y).max().unwrap();
        let runs: Vec<_> =
            composition.typing_runs.iter().filter(|run| run.rect.y == last_row).collect();
        assert_eq!(runs.len(), 2);
        let start = runs[0].start;
        assert!(runs.iter().all(|run| run.start == start));
        let entry = |buf: &Buffer, run: &TypingRun| -> Vec<String> {
            (run.rect.x..run.rect.right())
                .map(|x| buf[(x, run.rect.y)].symbol().to_owned())
                .collect()
        };

        let longest = runs.iter().map(|run| run.rect.width).max().unwrap();
        let mut player = Player::new(vec![scene], area);
        let mut elapsed = Duration::ZERO;
        let mut next = 0;
        while elapsed <= start + CHAR * (u32::from(longest) + 1) {
            let view = player.view();
            let buf = screen(view.composition, &view.playhead, area);
            // The first frame at or after `k` graphemes are due, which is less than a grapheme
            // before the next one is due.
            let due = start + CHAR * u32::try_from(next).unwrap();
            if elapsed >= due {
                let k = next;
                next += 1;
                for run in &runs {
                    let full = entry(&complete, run);
                    let shown = entry(&buf, run);
                    let width = usize::from(run.rect.width);
                    let expected: Vec<String> = full
                        .iter()
                        .enumerate()
                        .map(|(i, symbol)| {
                            if i < k {
                                symbol.clone()
                            } else {
                                " ".to_owned()
                            }
                        })
                        .collect();
                    assert_eq!(shown, expected, "{k} graphemes at {elapsed:?}");
                    let cursor = (run.rect.x..run.rect.right())
                        .filter(|&x| buf[(x, run.rect.y)].modifier.contains(Modifier::REVERSED))
                        .collect::<Vec<_>>();
                    let wanted = if k < width {
                        vec![run.rect.x + u16::try_from(k).unwrap()]
                    } else {
                        vec![]
                    };
                    assert_eq!(cursor, wanted, "cursor after {k} graphemes at {elapsed:?}");
                }
            }
            player.tick(FRAME);
            elapsed += FRAME;
        }
        assert!(next > usize::from(longest), "the entries finished typing");
    }

    /// Nothing types until the rows start, so the cursor first shows after the ranks.
    #[rstest]
    fn the_entries_are_typed_not_shown_whole(year: WrappedYear, area: Rect) {
        let user = vec![counted("cargo build --release", 40), counted("git", 7)];
        let scene = scene_of(user, many("a", 2), year).expect("there are commands");

        let sightings = play(scene, area);
        for name in ["cargo build --release", "git", "a1", "a2"] {
            let row = find(&sightings, &command(name));
            assert!(row.first() < row.last(), "{name} types over time");
        }
    }

    /// A shorter list shows only the ranks that it has, and joins the countdown once the countdown
    /// reaches its last row.
    #[rstest]
    #[case::fewer_agent_commands(
        many("u", 5),
        many("a", 2),
        &["u1", "a1", "u2", "a2", "u3", "u4", "u5"],
        &["u5", "u4", "u3", "u2", "a2", "u1", "a1"]
    )]
    #[case::fewer_user_commands(
        many("u", 2),
        many("a", 3),
        &["u1", "a1", "u2", "a2", "a3"],
        &["a3", "u2", "a2", "u1", "a1"]
    )]
    #[case::both_short(
        many("u", 3),
        many("a", 3),
        &["u1", "a1", "u2", "a2", "u3", "a3"],
        &["u3", "a3", "u2", "a2", "u1", "a1"]
    )]
    fn short_lists_join_the_countdown_at_their_last_row(
        year: WrappedYear,
        area: Rect,
        #[case] user: Vec<CommandCount>,
        #[case] agent: Vec<CommandCount>,
        #[case] ranks: &[&str],
        #[case] commands: &[&str],
    ) {
        let scene = scene_of(user, agent, year).expect("there are commands");

        let sightings = play(scene, area);
        let expected = countdown(&["You", "Your agents"], ranks, commands);
        assert_eq!(seen(&sightings), expected);
    }

    /// A list on its own counts down from its last rank up to its first.
    #[rstest]
    #[case::only_the_user(many("u", 5), Vec::new(), "You", &["u1", "u2", "u3", "u4", "u5"])]
    #[case::only_the_agents(
        Vec::new(),
        many("a", 5),
        "Your agents",
        &["a1", "a2", "a3", "a4", "a5"]
    )]
    #[case::only_the_user_with_fewer(many("u", 3), Vec::new(), "You", &["u1", "u2", "u3"])]
    fn one_sided_lists_reveal_alone(
        year: WrappedYear,
        area: Rect,
        #[case] user: Vec<CommandCount>,
        #[case] agent: Vec<CommandCount>,
        #[case] list: &str,
        #[case] ranks: &[&str],
    ) {
        let scene = scene_of(user, agent, year).expect("there are commands");

        let sightings = play(scene, area);
        let commands: Vec<&str> = ranks.iter().rev().copied().collect();
        assert_eq!(seen(&sightings), countdown(&[list], ranks, &commands));
    }

    /// Every cell that has appeared shows what the complete screen shows there, and stays until
    /// the screen leaves.
    #[rstest]
    fn layout_never_reflows_during_the_reveal(year: WrappedYear, area: Rect) {
        let user = vec![counted("cargo build --release", 40), counted("git", 7)];
        let scene = scene_of(user, many("a", 5), year).expect("there are commands");
        let mut player = Player::new(vec![scene], area);
        let complete = screen(player.view().composition, &Playhead::COMPLETE, area);

        let mut previous = Buffer::empty(area);
        let mut elapsed = Duration::ZERO;
        loop {
            let view = player.view();
            let frame = screen(view.composition, &view.playhead, area);
            for position in area.positions() {
                let symbol = frame[position].symbol();
                let was = previous[position].symbol();
                assert!(was == " " || symbol == was, "{position} at {elapsed:?}: {was:?} left");
                if symbol != " " {
                    let last = complete[position].symbol();
                    assert_eq!(symbol, last, "{position} at {elapsed:?}");
                }
            }
            if view.prompt.is_some() {
                break;
            }
            assert!(elapsed < LONG, "the scene never finished");
            previous = frame;
            player.tick(FRAME);
            elapsed += FRAME;
        }
    }

    #[rstest]
    fn revisit_and_skip_show_the_screen_complete(year: WrappedYear, area: Rect) {
        let top = scene_of(many("u", 5), many("a", 5), year).expect("there are commands");
        let after = Scene {
            name: "after",
            steps: vec![Step::Line(prose!("After"))],
            ending: Ending::WaitForKey,
        };
        let mut player = Player::new(vec![top, after], area);
        let complete = rows(&screen(player.view().composition, &Playhead::COMPLETE, area));

        // Three beats before the end of the countdown, space completes the screen at once.
        let duration = player.view().composition.segments[0].duration;
        player.tick(duration.saturating_sub(3 * BEAT_SHORT));
        assert_ne!(shown(&player, area), complete);
        player.input(Input::Next);
        assert_eq!(shown(&player, area), complete);

        player.input(Input::Next);
        player.tick(LONG);
        assert!(shown(&player, area).concat().contains("After"));
        player.input(Input::Left);
        assert_eq!(shown(&player, area), complete);
    }
}
