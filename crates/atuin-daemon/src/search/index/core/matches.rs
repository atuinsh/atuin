use std::sync::atomic::{AtomicUsize, Ordering};

use easy_cast::Conv;

use crate::search::index::core::{Score, SearchIndex};

/// The commands that a search has to match.
pub(super) enum Candidates {
    /// Every command of an index that has this many.
    All(usize),
    /// The commands at these indices, which are sorted.
    Listed(Vec<u32>),
}

impl Candidates {
    fn len(&self) -> usize {
        match self {
            Self::All(len) => *len,
            Self::Listed(indices) => indices.len(),
        }
    }

    /// The index of the candidate at `position`, which must be below [`Self::len`].
    fn index(&self, position: usize) -> u32 {
        match self {
            Self::All(_) => u32::conv(position),
            Self::Listed(indices) => indices[position],
        }
    }
}

/// Finds the best `limit` matches among `candidates`, which are commands of `index`.
pub(super) struct BestMatches<'a> {
    pub index: &'a SearchIndex,
    pub candidates: &'a Candidates,
    pub limit: usize,
}

impl BestMatches<'_> {
    /// The number of candidates that a thread matches and ranks at a time. A thread's buffers have
    /// room for one chunk, so they stay in the CPU's cache even if the index is large.
    const CHUNK_LEN: usize = 2048;

    /// The number of candidates from which a search uses several threads.
    const MIN_PARALLEL_LEN: usize = 10_000;

    /// The threads are spawned for every search. With more than this many, that costs more than it
    /// saves.
    const MAX_THREADS: usize = 8;

    /// Match the candidates with `matcher`. The scores are sorted, best first.
    pub fn find(&self, matcher: frizbee::Matcher) -> Vec<Score> {
        // An empty query matches every candidate with fuzzy score 0, so skip the matcher and rank
        // purely by frecency.
        if matcher.patterns().is_empty() {
            let mut best = BestScores::new(self.limit);
            for position in 0..self.candidates.len() {
                best.add(self.score(position, 0));
            }
            return best.into_sorted();
        }

        let next_chunk = AtomicUsize::new(0);
        let threads = self.threads();
        if threads == 1 {
            return self.match_chunks(matcher, &next_chunk).into_sorted();
        }
        let match_chunks = || self.match_chunks(matcher.clone(), &next_chunk);
        std::thread::scope(|scope| {
            // The current thread matches chunks too, so spawn one thread less.
            let others: Vec<_> = (1..threads).map(|_| scope.spawn(match_chunks)).collect();
            let mut best = match_chunks();
            for other in others {
                best.merge(other.join().expect("a search thread panicked"));
            }
            best.into_sorted()
        })
    }

    /// The number of threads to use.
    fn threads(&self) -> usize {
        let len = self.candidates.len();
        if len < Self::MIN_PARALLEL_LEN {
            return 1;
        }
        std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(Self::MAX_THREADS)
            .min(len.div_ceil(Self::CHUNK_LEN))
    }

    /// Match one chunk after another, until `next_chunk` is past the last one. Threads that share
    /// `next_chunk` share the work.
    fn match_chunks(&self, mut matcher: frizbee::Matcher, next_chunk: &AtomicUsize) -> BestScores {
        let len = self.candidates.len();
        let commands = &self.index.haystack;
        let mut best = BestScores::new(self.limit);
        let mut haystacks: Vec<&str> = Vec::new();
        loop {
            let start = next_chunk.fetch_add(1, Ordering::Relaxed) * Self::CHUNK_LEN;
            if start >= len {
                return best;
            }
            let chunk = start..len.min(start + Self::CHUNK_LEN);
            haystacks.clear();
            match self.candidates {
                Candidates::All(_) => haystacks.extend(commands[chunk].iter().map(|text| &**text)),
                Candidates::Listed(indices) => haystacks
                    .extend(indices[chunk].iter().map(|&index| &*commands[usize::conv(index)])),
            }
            for found in matcher.match_list(&haystacks) {
                best.add(self.score(start + usize::conv(found.index), found.score));
            }
        }
    }

    /// The score of the candidate at `position`.
    fn score(&self, position: usize, fuzzy_score: u16) -> Score {
        let index = self.candidates.index(position);
        Score {
            fuzzy_score,
            frecency: self.index.frecency[usize::conv(index)],
            index,
        }
    }
}

/// Keeps the best `limit` of the scores that are added.
struct BestScores {
    limit: usize,
    /// The best scores so far, in any order, and up to `limit` others.
    scores: Vec<Score>,
    /// There are at least `limit` scores that are better than this one.
    cutoff: Option<Score>,
}

impl BestScores {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            scores: Vec::new(),
            cutoff: None,
        }
    }

    fn add(&mut self, score: Score) {
        if self.cutoff.is_some_and(|cutoff| score >= cutoff) {
            return;
        }
        self.scores.push(score);
        // Dropping the others takes linear time, so wait until they are half of the scores.
        if self.scores.len() / 2 >= self.limit {
            self.drop_others();
        }
    }

    fn drop_others(&mut self) {
        if self.scores.len() > self.limit {
            let (_, &mut best_other, _) = self.scores.select_nth_unstable(self.limit);
            self.cutoff = Some(best_other);
            self.scores.truncate(self.limit);
        }
    }

    fn merge(&mut self, other: Self) {
        for score in other.scores {
            self.add(score);
        }
    }

    /// The scores that were kept, best first.
    fn into_sorted(mut self) -> Vec<Score> {
        self.drop_others();
        self.scores.sort_unstable();
        self.scores
    }
}
