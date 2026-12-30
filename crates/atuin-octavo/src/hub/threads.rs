//! Hub calls for a user's own threads on Octavo: lookup, their shares and links, and labels.

use tonic::Code;
use url::Url;
use uuid::Uuid;

use super::{HubCallError, HubLogin};
use crate::pb;

/// Colors the hub's web app gives a new label (`colorFor` in
/// `web/apps/hub/src/models/label-colors.ts`), so a label made here matches one made there.
const LABEL_COLORS: [&str; 12] = [
    "da5f8b", "e06351", "d37300", "b58800", "839c00", "2ea957", "00ad93", "00a7c4", "0099e6",
    "6a87f0", "9f75e1", "c467bd",
];

/// A share's link; anyone holding it can open the share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareLink {
    share: Uuid,
    token: String,
}

impl ShareLink {
    fn of(share: &pb::Share) -> Option<Self> {
        let token = share.management.as_ref()?.link_token.clone()?;
        let share = Uuid::from_slice(&share.id.as_ref()?.value).ok()?;
        Some(Self { share, token })
    }

    /// Build the link's URL on the web app at `hub`, as `https://hub.atuin.sh/s/<share>#<token>`.
    pub fn url(&self, hub: &Url) -> Result<Url, url::ParseError> {
        let mut url = hub.join(&format!("s/{}", self.share))?;
        url.set_fragment(Some(&self.token));
        Ok(url)
    }
}

/// What looking for a thread among the user's found.
#[derive(Debug)]
pub enum ThreadLookup {
    Found(Box<pb::Thread>),
    /// Every thread of the harness was read, and none matches.
    NotStored,
    /// None of the pages read holds it; the token of the next page to read.
    NotFoundYet(String),
}

impl HubLogin {
    /// Find the thread the user authored as `session`: one of their own, or one that an
    /// organization they belong to owns. A hub that takes no `session` has only the user's own
    /// threads searched, the 5000 most recently active of the harness.
    pub async fn find_thread(
        &self,
        session: &pb::HarnessSession,
    ) -> Result<ThreadLookup, HubCallError> {
        /// How many pages are read: the thread a user acts on is one they're working in.
        const PAGES: usize = 25;

        let mut page_token = String::new();
        for _ in 0..PAGES {
            match self.find_thread_in_page(session, page_token).await? {
                ThreadLookup::NotFoundYet(next) => page_token = next,
                found @ (ThreadLookup::Found(_) | ThreadLookup::NotStored) => return Ok(found),
            }
        }
        Ok(ThreadLookup::NotFoundYet(page_token))
    }

    /// Look for the thread the user authored as `session`, as [`Self::find_thread`] does. A hub
    /// that takes no `session` has one page of the user's own threads of the harness searched,
    /// the most recently active first. An empty `page_token` reads the first page.
    pub async fn find_thread_in_page(
        &self,
        session: &pb::HarnessSession,
        page_token: String,
    ) -> Result<ThreadLookup, HubCallError> {
        const PAGE_SIZE: u32 = 200;

        let request = self.caller.request(pb::ListThreadsRequest {
            filter: Some(pb::ThreadFilter {
                include_subagents: true,
                harness: Some(session.harness.clone()),
                ..pb::ThreadFilter::default()
            }),
            page_size: PAGE_SIZE,
            page_token,
            share: None,
            org_slug: None,
            // The hub answers with this thread alone, and finds it when an organization owns it.
            // A hub that takes no `session` answers with a page of the user's own threads.
            session: Some(session.clone()),
        });
        let page = self
            .caller
            .service
            .clone()
            .list_threads(request)
            .await
            .map_err(HubCallError::from)?
            .into_inner();
        if let Some(thread) =
            page.threads.into_iter().find(|thread| thread.session.as_ref() == Some(session))
        {
            return Ok(ThreadLookup::Found(Box::new(thread)));
        }
        if page.next_page_token.is_empty() {
            return Ok(ThreadLookup::NotStored);
        }
        Ok(ThreadLookup::NotFoundYet(page.next_page_token))
    }

    /// Get a link that opens `thread` to anyone holding it, creating a link-only share if no
    /// share of it has one.
    pub async fn thread_link(&self, thread: &pb::UuidV7) -> Result<ShareLink, HubCallError> {
        let shares = self.thread_shares(thread, SharesOf::WholeThread).await?;
        if let Some(link) = shares.iter().find_map(ShareLink::of) {
            return Ok(link);
        }

        // A link is never added to a share the thread has: setting a share's audience restates its
        // organizations, which would open it again to one closed since they were read.
        let request = self.caller.request(pb::CreateShareRequest {
            id: Some(pb::UuidV7::mint()),
            target: Some(pb::ShareTarget::of_thread(thread)),
            audience: Some(pb::ShareAudience {
                link: true,
                ..Default::default()
            }),
        });
        let created = self
            .caller
            .service
            .clone()
            .create_share(request)
            .await
            .map_err(HubCallError::from)?
            .into_inner();
        created.share.as_ref().and_then(ShareLink::of).ok_or(HubCallError::Incomplete("share link"))
    }

    /// Delete every share of `thread`, whole or an excerpt, so that no link and no organization
    /// opens any of it.
    pub async fn delete_thread_shares(&self, thread: &pb::Thread) -> Result<(), HubCallError> {
        let id = thread.id.clone().ok_or(HubCallError::Incomplete("thread id"))?;
        // A hub older than `thread_id` ignores it, and lists the caller's own shares rather than
        // those of the thread's owner, which may be an organization; by target it lists the
        // owner's whole-thread shares on every hub.
        let whole = self.thread_shares(&id, SharesOf::WholeThread).await?;
        let mut shares = self.thread_shares(&id, SharesOf::AnyPart).await?;
        shares.retain(|share| !whole.iter().any(|other| other.id == share.id));
        shares.extend(whole);
        for share in shares {
            let id = share.id.ok_or(HubCallError::Incomplete("share id"))?;
            let request = self.caller.request(pb::DeleteShareRequest { id: Some(id) });
            match self.caller.service.clone().delete_share(request).await {
                Ok(_response) => {}
                // Deleted since it was listed.
                Err(status) if status.code() == Code::NotFound => {}
                Err(status) => return Err(status.into()),
            }
        }
        Ok(())
    }

    /// List the shares of `thread` that `of` names, newest first.
    async fn thread_shares(
        &self,
        thread: &pb::UuidV7,
        of: SharesOf,
    ) -> Result<Vec<pb::Share>, HubCallError> {
        let (target, thread_id) = match of {
            SharesOf::WholeThread => (Some(pb::ShareTarget::of_thread(thread)), None),
            SharesOf::AnyPart => (None, Some(thread.clone())),
        };
        let mut shares = Vec::new();
        let mut page_token = String::new();
        loop {
            let request = self.caller.request(pb::ListSharesRequest {
                target: target.clone(),
                thread_id: thread_id.clone(),
                page_size: 0,
                page_token,
            });
            let page = self
                .caller
                .service
                .clone()
                .list_shares(request)
                .await
                .map_err(HubCallError::from)?
                .into_inner();
            // A hub older than `thread_id` ignores it and lists every share of the owner's.
            shares.extend(page.shares.into_iter().filter(|share| share.is_of(thread)));
            if page.next_page_token.is_empty() {
                return Ok(shares);
            }
            page_token = page.next_page_token;
        }
    }

    /// Add the labels named `names` to `thread`, creating any the user lacks, and return the
    /// names of all its labels.
    pub async fn add_labels(
        &self,
        thread: &pb::Thread,
        names: &[String],
    ) -> Result<Vec<String>, HubCallError> {
        let id = thread.id.clone().ok_or(HubCallError::Incomplete("thread id"))?;
        let mut labels = self.labels().await?;
        let mut ids = thread.label_ids.clone();
        let mut missing: Vec<&str> = Vec::new();
        for name in names {
            let Some(label) = labels.iter().find(|label| label.is_named(name)) else {
                if !missing.iter().any(|other| other.to_lowercase() == name.to_lowercase()) {
                    missing.push(name);
                }
                continue;
            };
            let label_id = label.id.clone().ok_or(HubCallError::Incomplete("label id"))?;
            if !ids.contains(&label_id) {
                ids.push(label_id);
            }
        }

        // Checked before any label is created, so a call the hub would refuse leaves none behind.
        let count = ids.len() + missing.len();
        if count > pb::SetThreadLabelsRequest::MAX_LABELS {
            return Err(HubCallError::TooManyLabels {
                count,
                max: pb::SetThreadLabelsRequest::MAX_LABELS,
            });
        }
        for name in missing {
            let created = self.create_label(name).await?;
            let label_id = created.id.clone().ok_or(HubCallError::Incomplete("label id"))?;
            if !ids.contains(&label_id) {
                ids.push(label_id);
            }
            labels.push(created);
        }

        let request = self.caller.request(pb::SetThreadLabelsRequest {
            thread_id: Some(id),
            label_ids: ids.clone(),
        });
        self.caller.service.clone().set_thread_labels(request).await.map_err(HubCallError::from)?;
        Ok(labels
            .into_iter()
            .filter(|label| label.id.as_ref().is_some_and(|id| ids.contains(id)))
            .map(|label| label.name)
            .collect())
    }

    async fn labels(&self) -> Result<Vec<pb::Label>, HubCallError> {
        let request = self.caller.request(pb::ListLabelsRequest {});
        let labels =
            self.caller.service.clone().list_labels(request).await.map_err(HubCallError::from)?;
        Ok(labels.into_inner().labels)
    }

    async fn create_label(&self, name: &str) -> Result<pb::Label, HubCallError> {
        let request = self.caller.request(pb::CreateLabelRequest {
            label: Some(pb::Label {
                id: Some(pb::UuidV7::mint()),
                name: name.to_owned(),
                color: pb::Label::color_for(name).to_owned(),
                description: String::new(),
            }),
        });
        match self.caller.service.clone().create_label(request).await {
            Ok(created) => created.into_inner().label.ok_or(HubCallError::Incomplete("label")),
            Err(status) if status.code() == Code::InvalidArgument => {
                Err(HubCallError::InvalidLabel(name.to_owned(), status))
            }
            // Another call created it since the labels were listed.
            Err(status) if status.code() == Code::AlreadyExists => self
                .labels()
                .await?
                .into_iter()
                .find(|label| label.is_named(name))
                .ok_or_else(|| status.into()),
            Err(status) => Err(status.into()),
        }
    }

    /// Search the calling user's personal threads on Atuin Hub by relevance.
    pub async fn search_threads(
        &self,
        terms: Vec<String>,
        page_size: u32,
    ) -> Result<Vec<pb::ThreadHit>, HubCallError> {
        let request = self.caller.request(pb::SearchThreadsRequest {
            query: Some(pb::ThreadQuery {
                filter: Some(pb::ThreadFilter {
                    include_subagents: false,
                    ..pb::ThreadFilter::default()
                }),
                terms,
                prefix_last_term: false,
                roles: Vec::new(),
                active_after: None,
                active_before: None,
            }),
            order: pb::ThreadOrder::Relevance as i32,
            page_size: page_size.min(50),
            page_token: String::new(),
        });
        let resp = self
            .caller
            .service
            .clone()
            .search_threads(request)
            .await
            .map_err(HubCallError::from)?
            .into_inner();
        Ok(resp.hits)
    }

    /// Search threads owned by `org_slug` on Atuin Hub by relevance.
    pub async fn search_org_threads(
        &self,
        org_slug: &str,
        terms: Vec<String>,
        page_size: u32,
    ) -> Result<Vec<pb::ThreadHit>, HubCallError> {
        let request = self.caller.request(pb::SearchOrgThreadsRequest {
            org_slug: org_slug.to_owned(),
            query: Some(pb::ThreadQuery {
                filter: Some(pb::ThreadFilter {
                    include_subagents: false,
                    ..pb::ThreadFilter::default()
                }),
                terms,
                prefix_last_term: false,
                roles: Vec::new(),
                active_after: None,
                active_before: None,
            }),
            order: pb::ThreadOrder::Relevance as i32,
            page_size: page_size.min(50),
            page_token: String::new(),
        });
        let resp = self
            .caller
            .service
            .clone()
            .search_org_threads(request)
            .await
            .map_err(HubCallError::from)?
            .into_inner();
        Ok(resp.hits)
    }

    /// Page through `thread_id` (optionally scoped to `org_slug`) up to `max_pages`, retaining
    /// only the last `keep_tail` messages in memory.
    ///
    /// Returns `(tail_messages, reached_end)` where `reached_end` is `true` iff pagination reached
    /// the actual end of the thread (no remaining `next_page_token`). Callers should preserve the
    /// thread's `last_reply` when `reached_end` is `false` instead of replacing it with mid-thread
    /// messages.
    pub async fn list_thread_messages(
        &self,
        thread_id: pb::UuidV7,
        org_slug: Option<String>,
        page_size: u32,
        max_pages: usize,
        keep_tail: usize,
    ) -> Result<(Vec<pb::ThreadMessage>, bool), HubCallError> {
        use std::collections::VecDeque;

        let tail_cap = keep_tail.max(1);
        let mut tail: VecDeque<pb::ThreadMessage> = VecDeque::with_capacity(tail_cap);
        let mut page_token = String::new();
        let mut reached_end = false;

        for _ in 0..max_pages.max(1) {
            let request = self.caller.request(pb::ListThreadMessagesRequest {
                thread_id: Some(thread_id.clone()),
                page_size: page_size.min(200),
                page_token,
                share: None,
                org_slug: org_slug.clone(),
            });
            let resp = self
                .caller
                .service
                .clone()
                .list_thread_messages(request)
                .await
                .map_err(HubCallError::from)?
                .into_inner();
            for msg in resp.messages {
                if tail.len() >= tail_cap {
                    tail.pop_front();
                }
                tail.push_back(msg);
            }
            if resp.next_page_token.is_empty() {
                reached_end = true;
                break;
            }
            page_token = resp.next_page_token;
        }
        Ok((tail.into_iter().collect(), reached_end))
    }
}

/// Which of a thread's shares [`HubLogin::thread_shares`] lists.
#[derive(Clone, Copy)]
enum SharesOf {
    /// Those of the whole thread.
    WholeThread,
    /// Those of the whole thread and of excerpts of it.
    AnyPart,
}

impl pb::ShareTarget {
    fn of_thread(thread: &pb::UuidV7) -> Self {
        Self {
            target: Some(pb::share_target::Target::Thread(pb::SharedThread {
                id: Some(thread.clone()),
            })),
        }
    }
}

impl pb::Share {
    /// Whether this share is of `thread`, whole or in part.
    fn is_of(&self, thread: &pb::UuidV7) -> bool {
        let shared = match self.target.as_ref().and_then(|target| target.target.as_ref()) {
            Some(pb::share_target::Target::Thread(shared)) => shared.id.as_ref(),
            Some(pb::share_target::Target::Excerpt(excerpt)) => excerpt.thread_id.as_ref(),
            None => None,
        };
        shared == Some(thread)
    }
}

impl pb::SetThreadLabelsRequest {
    /// The `max_items` of `label_ids` in `hub_service.proto`.
    const MAX_LABELS: usize = 20;
}

impl pb::Label {
    /// Whether this label has `name`, ignoring case, as the hub compares label names.
    fn is_named(&self, name: &str) -> bool {
        self.name.to_lowercase() == name.to_lowercase()
    }

    /// Pick a new label's color from [`LABEL_COLORS`] by the FNV-1a hash of its lowercase name.
    fn color_for(name: &str) -> &'static str {
        const OFFSET_BASIS: u32 = 0x811c_9dc5;
        const PRIME: u32 = 0x0100_0193;

        let hash = name
            .to_lowercase()
            .chars()
            .fold(OFFSET_BASIS, |hash, char| (hash ^ u32::from(char)).wrapping_mul(PRIME));
        LABEL_COLORS[hash as usize % LABEL_COLORS.len()]
    }
}
