mod record;
pub(crate) use record::{RecordMatcher, record_layout};
mod simple;
mod postings;
#[cfg(test)]
mod simple_reference;
pub(crate) use simple::SimpleParser;
mod wide6;
pub(crate) use wide6::Wide6Matcher;
mod chain;
mod compact;
mod short;

pub(crate) use chain::Matcher;
pub(crate) use compact::CompactMatcher;
pub(crate) use short::short_period;
use chain::Match;

// Statically dispatched: ordinary levels use the unchanged classic matcher;
// large level-9 chunks use the compact two-hop matcher.
pub(crate) trait MatchFinder {
    fn reset(&mut self);
    #[inline(always)] fn configure(&mut self, _wide:bool) {}
    fn reindex(&mut self, x: &[u8], from: usize, to: usize);
    fn insert(&mut self, x: &[u8], pos: usize);
    #[inline(always)]
    fn insert_run(&mut self,x:&[u8],from:usize,to:usize) {
        for p in from..to.min(x.len().saturating_sub(3)) { self.insert(x,p); }
    }
    // Explicit accepted-match callback permits only evidence-specific
    // matchers to index an already verified record stride less densely.
    // All preexisting matchers preserve their exact insertion behavior.
    #[inline(always)] fn insert_match(&mut self,x:&[u8],from:usize,to:usize,_distance:usize) {
        self.insert_run(x,from,to);
    }
    #[inline(always)] fn second_lazy(&self, _best: Match) -> bool { true }
    fn search(&mut self, x: &[u8], pos: usize, depth: usize, nice: u16) -> Match;
    #[inline(always)]
    fn search_above(&mut self, x: &[u8], pos: usize, depth: usize, nice: u16, cutoff: i32) -> Match {
        let best = self.search(x,pos,depth,nice);
        if best.saving > cutoff { best } else { Match::default() }
    }
    fn search_at(&self, x: &[u8], pos: usize, depth: usize, nice: u16) -> Match;
    fn skip_probe(&mut self, x: &[u8], pos: usize) -> Match;
}

impl MatchFinder for Matcher {
    #[inline(always)] fn configure(&mut self,wide:bool) { self.short_limit = if wide {8192} else {64}; }

    #[inline(always)] fn reset(&mut self) { Matcher::reset(self) }
    #[inline(always)] fn reindex(&mut self, x: &[u8], from: usize, to: usize) {
        Matcher::reindex(self, x, from, to)
    }
    #[inline(always)] fn insert(&mut self, x: &[u8], pos: usize) { Matcher::insert(self, x, pos) }
    #[inline(always)] fn search(&mut self, x: &[u8], pos: usize, depth: usize, nice: u16) -> Match {
        Matcher::search(self, x, pos, depth, nice)
    }
    #[inline(always)] fn search_at(&self, x: &[u8], pos: usize, depth: usize, nice: u16) -> Match {
        Matcher::search_at(self, x, pos, depth, nice)
    }
    #[inline(always)] fn skip_probe(&mut self, x: &[u8], pos: usize) -> Match {
        Matcher::skip_probe(self, x, pos)
    }
}
