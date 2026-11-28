//! One ranked matcher for every list the client searches.
//!
//! Slash commands, file mentions, skills, models, sessions and settings all ask
//! the same question — *which of these does this word mean?* — so they ask it
//! here. A caller supplies a query and a candidate and gets back either nothing
//! or a [`Match`]: how strong the match is, and **which characters of the
//! candidate matched**.
//!
//! The positions are character offsets into the candidate as the person wrote
//! it, not into a folded copy, so a caller can highlight the original string
//! without re-deriving the alignment. Folding is what makes this necessary:
//! `İ` lowercases to two characters, and a byte- or char-index into the folded
//! text would point at the wrong letter.
//!
//! Tiers, strongest first. The first tier that applies wins; the score orders
//! candidates against each other.
//!
//! | Tier | Query | Candidate |
//! |---|---|---|
//! | exact | `plan` | `plan` |
//! | prefix | `pl` | `plan` |
//! | word | `plan` | `set-plan-mode` |
//! | substring | `lan` | `plan` |
//! | subsequence | `pln` | `plan` |
//! | typo | `plna` | `plan` |
//!
//! Within a tier a shorter candidate scores higher, so a query that names one
//! item outranks a query that merely appears inside a longer one. [`rank`]
//! keeps the caller's order as the tiebreak, so a list stays in registry order
//! when nothing distinguishes its rows.
//!
//! The typo tier is deliberately narrow: one adjacent transposition or one
//! substitution, and only for queries of three characters or more. A looser
//! rule makes every query match everything, which is worse than not matching.

#![forbid(unsafe_code)]

/// A candidate that matched, with the strength of the match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Higher is a better match. Comparable only within one query.
    pub score: u32,
    /// Character offsets into the candidate that the query matched, ascending
    /// and free of duplicates.
    pub positions: Vec<usize>,
}

/// Match `query` against `candidate`, or return `None` when nothing applies.
///
/// An empty query matches every candidate with a score of zero and no
/// positions: that is what a bare `/` asks for, and the caller's own order
/// decides the list.
#[must_use]
pub fn best(query: &str, candidate: &str) -> Option<Match> {
    let folded_query = fold(query);
    if folded_query.chars.is_empty() {
        return Some(Match {
            score: 0,
            positions: Vec::new(),
        });
    }
    let folded_candidate = fold(candidate);

    if let Some(found) = exact(&folded_query, &folded_candidate) {
        return Some(found);
    }
    if let Some(found) = prefix(&folded_query, &folded_candidate) {
        return Some(found);
    }
    if let Some(found) = word(&folded_query, &folded_candidate) {
        return Some(found);
    }
    // A single letter is not a search: `/t` means the names that start with
    // `t`, not every name that happens to contain one. Loose tiers start at
    // two characters.
    if folded_query.len() < 2 {
        return None;
    }
    if let Some(found) = substring(&folded_query, &folded_candidate) {
        return Some(found);
    }
    if let Some(found) = subsequence(&folded_query, &folded_candidate) {
        return Some(found);
    }
    typo(&folded_query, &folded_candidate)
}

/// Match every candidate and return the hits, best first.
///
/// The rows keep the order they were given in whenever their scores tie, so a
/// list with no query stays in registry order. `key` names the text a row is
/// matched against; the row itself is returned untouched.
#[must_use]
pub fn rank<'a, T>(
    query: &str,
    items: &'a [T],
    key: impl Fn(&'a T) -> &'a str,
) -> Vec<(&'a T, Match)> {
    let mut hits: Vec<(usize, &'a T, Match)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| best(query, key(item)).map(|found| (index, item, found)))
        .collect();
    hits.sort_by(
        |(left_index, left, left_match), (right_index, right, right_match)| {
            right_match
                .score
                .cmp(&left_match.score)
                .then_with(|| left_index.cmp(right_index))
                .then_with(|| key(left).cmp(key(right)))
        },
    );
    hits.into_iter()
        .map(|(_, item, found)| (item, found))
        .collect()
}

/// Tier boundaries. Kept far apart so a within-tier bonus can never lift one
/// tier over the next.
const EXACT: u32 = 1000;
const PREFIX: u32 = 800;
const WORD: u32 = 600;
const SUBSTRING: u32 = 400;
const SUBSEQUENCE: u32 = 200;
const TYPO: u32 = 100;

/// A candidate's characters folded for comparison, with the offset each folded
/// character came from. `İ` folds to two characters, so the two cannot be
/// assumed to line up.
struct Folded {
    chars: Vec<char>,
    origin: Vec<usize>,
}

fn fold(text: &str) -> Folded {
    let mut chars = Vec::with_capacity(text.len());
    let mut origin = Vec::with_capacity(text.len());
    for (index, character) in text.chars().enumerate() {
        for folded in character.to_lowercase() {
            chars.push(folded);
            origin.push(index);
        }
    }
    Folded { chars, origin }
}

impl Folded {
    fn len(&self) -> usize {
        self.chars.len()
    }

    /// Map folded offsets back to offsets in the original text, ascending and
    /// unique. Two folded characters from one original collapse to one entry.
    fn to_original(&self, folded: impl IntoIterator<Item = usize>) -> Vec<usize> {
        let mut out: Vec<usize> = folded.into_iter().map(|at| self.origin[at]).collect();
        out.dedup();
        out
    }

    /// How much a tighter match is worth: the fraction of the candidate the
    /// query covers, scaled into the tier's headroom.
    fn tightness(&self, query_len: usize, extra: u32) -> u32 {
        let len = self.len().max(1);
        let covered = u32::try_from(query_len.min(len) * 2000 / len).unwrap_or(0);
        covered / 100 + extra
    }
}

fn exact(query: &Folded, candidate: &Folded) -> Option<Match> {
    (query.chars == candidate.chars).then(|| Match {
        score: EXACT + 200,
        positions: candidate.to_original(0..candidate.len()),
    })
}

fn prefix(query: &Folded, candidate: &Folded) -> Option<Match> {
    if query.len() > candidate.len() || candidate.chars[..query.len()] != query.chars[..] {
        return None;
    }
    let mut score = PREFIX + candidate.tightness(query.len(), 0);
    if candidate.len() > query.len() {
        // A prefix that is itself a whole word outranks one that is the first
        // letters of a longer word: `plan` names `plan-mode` better than `pl`
        // names `plugins`.
        if candidate
            .chars
            .get(query.len())
            .is_some_and(|next| is_separator(*next))
        {
            score += 80;
        }
    }
    Some(Match {
        score,
        positions: candidate.to_original(0..query.len()),
    })
}

fn word(query: &Folded, candidate: &Folded) -> Option<Match> {
    let mut best_here: Option<(u32, usize)> = None;
    for start in 1..candidate.len() {
        if !is_separator(candidate.chars[start - 1]) {
            continue;
        }
        let end = start + query.len();
        if end > candidate.len() || candidate.chars[start..end] != query.chars[..] {
            continue;
        }
        let score = WORD
            + candidate.tightness(query.len(), 0)
            + u32::try_from(candidate.len() - end)
                .map_or(0, |tail| 40_u32.saturating_sub(tail.min(40)));
        if best_here.is_none_or(|(previous, _)| score > previous) {
            best_here = Some((score, start));
        }
    }
    best_here.map(|(score, start)| Match {
        score,
        positions: candidate.to_original(start..start + query.len()),
    })
}

fn substring(query: &Folded, candidate: &Folded) -> Option<Match> {
    let start = candidate
        .chars
        .windows(query.len())
        .position(|window| window == query.chars.as_slice())?;
    Some(Match {
        score: SUBSTRING + candidate.tightness(query.len(), 0),
        positions: candidate.to_original(start..start + query.len()),
    })
}

fn subsequence(query: &Folded, candidate: &Folded) -> Option<Match> {
    let mut positions = Vec::with_capacity(query.len());
    let mut at = 0;
    for wanted in &query.chars {
        let found = candidate.chars[at..]
            .iter()
            .position(|held| held == wanted)?;
        positions.push(at + found);
        at += found + 1;
    }
    // A compact subsequence is a better guess than a scattered one: `/pln`
    // reaching `plan` should beat it reaching `permissions-list-now`.
    let span = positions.last()? - positions[0] + 1;
    let compact = u32::try_from(span.min(200)).unwrap_or(200);
    let spread = u32::try_from(query.len()).unwrap_or(1) * 200 / compact;
    let mut score = SUBSEQUENCE + spread + candidate.tightness(query.len(), 0) / 2;
    if positions.first() == Some(&0) {
        score += 40;
    }
    Some(Match {
        score,
        positions: candidate.to_original(positions),
    })
}

/// One adjacent transposition or one substitution, for queries of three
/// characters or more.
fn typo(query: &Folded, candidate: &Folded) -> Option<Match> {
    if query.len() < 3 || query.len().abs_diff(candidate.len()) > 1 {
        return None;
    }
    if query.len() == candidate.len() {
        let differing: Vec<usize> = (0..query.len())
            .filter(|at| query.chars[*at] != candidate.chars[*at])
            .collect();
        match differing.as_slice() {
            [] => None,
            [only] => Some(Match {
                score: TYPO + candidate.tightness(query.len(), 0) / 2,
                positions: candidate.to_original(0..=*only.min(&(candidate.len() - 1))),
            }),
            [left, right] if right == &(left + 1) => {
                let swapped = query.chars[*left] == candidate.chars[*right]
                    && query.chars[*right] == candidate.chars[*left];
                swapped.then(|| Match {
                    score: TYPO + 40 + candidate.tightness(query.len(), 0) / 2,
                    positions: candidate.to_original(0..candidate.len()),
                })
            }
            _ => None,
        }
    } else if query.len() > candidate.len() {
        // One extra character typed: `plans` for `plan`.
        let shorter = &query.chars;
        (0..shorter.len())
            .any(|skip| {
                let mut rest = shorter.to_vec();
                rest.remove(skip);
                rest == candidate.chars
            })
            .then(|| Match {
                score: TYPO + candidate.tightness(candidate.len(), 0) / 2,
                positions: candidate.to_original(0..candidate.len()),
            })
    } else {
        // One character left out: `lan` for `plan`.
        let longer = &candidate.chars;
        (0..longer.len())
            .any(|skip| {
                let mut rest = longer.clone();
                rest.remove(skip);
                rest == query.chars
            })
            .then(|| Match {
                score: TYPO + candidate.tightness(query.len(), 0) / 2,
                positions: candidate.to_original(0..query.len()),
            })
    }
}

fn is_separator(character: char) -> bool {
    matches!(character, '-' | '_' | ' ' | '.' | '/' | ':' | '\u{0}')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(query: &str, candidate: &str) -> Option<u32> {
        best(query, candidate).map(|found| found.score)
    }

    #[test]
    fn an_empty_query_matches_everything_without_positions() {
        let found = best("", "anything").expect("an empty query matches");
        assert_eq!(found.score, 0);
        assert!(found.positions.is_empty());
    }

    #[test]
    fn the_tiers_rank_in_order() {
        let exact = score("plan", "plan").expect("exact");
        let prefix = score("pl", "plan").expect("prefix");
        let word = score("plan", "set-plan-mode").expect("word");
        let substring = score("lan", "plan").expect("substring");
        let subseq = score("pln", "plan").expect("subsequence");
        let typo = score("plna", "plan").expect("typo");
        assert!(exact > prefix, "{exact} > {prefix}");
        assert!(prefix > word, "{prefix} > {word}");
        assert!(word > substring, "{word} > {substring}");
        assert!(substring > subseq, "{substring} > {subseq}");
        assert!(subseq > typo, "{subseq} > {typo}");
    }

    #[test]
    fn the_vowel_short_query_reaches_the_command_it_names() {
        assert_eq!(
            best("pln", "plan").expect("pln reaches plan").positions,
            vec![0, 1, 3]
        );
    }

    #[test]
    fn a_tighter_candidate_beats_a_longer_one() {
        let short = score("pl", "plan").expect("plan");
        let long = score("pl", "plugins").expect("plugins");
        assert!(short > long, "{short} > {long}");
    }

    #[test]
    fn one_transposition_still_finds_the_word() {
        assert!(best("hlep", "help").is_some(), "hlep -> help");
        assert!(best("plna", "plan").is_some(), "plna -> plan");
    }

    #[test]
    fn one_substitution_still_finds_the_word() {
        assert!(best("hxlp", "help").is_some(), "hxlp -> help");
    }

    #[test]
    fn a_short_query_never_takes_the_typo_tier() {
        assert!(
            best("zz", "ab").is_none(),
            "two characters cannot be one typo away"
        );
    }

    #[test]
    fn an_unrelated_word_matches_nothing() {
        assert!(best("zzzz", "plan").is_none());
        assert!(best("qqqq", "help").is_none());
    }

    #[test]
    fn case_is_folded_both_ways() {
        let lower = score("plan", "plan");
        assert_eq!(lower, score("PLAN", "plan"));
        assert_eq!(lower, score("Plan", "PLAN"));
        assert_eq!(lower, score("pLaN", "PlAn"));
    }

    #[test]
    fn positions_point_into_the_original_text_across_a_folding_expansion() {
        // `İ` lowercases to `i` + U+0307, so the folded text is one character
        // longer than the original and a folded offset would be wrong.
        let found = best("istanbul", "İstanbul").expect("folds to a match");
        assert_eq!(found.positions.first(), Some(&0));
        assert!(
            found
                .positions
                .iter()
                .all(|at| *at < "İstanbul".chars().count()),
            "{:?} must stay inside the original text",
            found.positions
        );
    }

    #[test]
    fn positions_are_ascending_unique_and_inside_the_candidate() {
        let candidate = "workspace-root";
        for query in ["wr", "wsp", "root", "workspace"] {
            let found = best(query, candidate).unwrap_or_else(|| panic!("{query} matches"));
            assert!(
                found.positions.windows(2).all(|pair| pair[0] < pair[1]),
                "{query}: {:?}",
                found.positions
            );
            assert!(
                found
                    .positions
                    .iter()
                    .all(|at| *at < candidate.chars().count())
            );
        }
    }

    #[test]
    fn rank_keeps_the_given_order_on_a_tie() {
        let items = ["/status", "/sessions", "/start"];
        let ranked: Vec<&str> = rank("", &items, |item| item)
            .into_iter()
            .map(|(item, _)| *item)
            .collect();
        assert_eq!(ranked, items);
    }

    #[test]
    fn rank_puts_the_best_match_first() {
        let items = ["/permissions", "/plugins", "/plan"];
        let ranked: Vec<&str> = rank("pln", &items, |item| item)
            .into_iter()
            .map(|(item, _)| *item)
            .collect();
        assert_eq!(ranked.first(), Some(&"/plan"));
        assert!(ranked.contains(&"/plugins"));
    }

    #[test]
    fn rank_is_deterministic() {
        let items = ["/compact", "/context", "/connect", "/config"];
        let once: Vec<&str> = rank("con", &items, |item| item)
            .into_iter()
            .map(|(item, _)| *item)
            .collect();
        let twice: Vec<&str> = rank("con", &items, |item| item)
            .into_iter()
            .map(|(item, _)| *item)
            .collect();
        assert_eq!(once, twice);
    }
}
