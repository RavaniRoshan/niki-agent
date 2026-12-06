//! Matching a draft against the slash commands while it is typed.

use niki_commands::{COMMANDS, CommandInfo};
use niki_fuzzy::Match;

use crate::usage::CommandUsage;

/// How many commands the list shows at once.
pub const MAX_COMPLETIONS: usize = 6;

/// The commands one draft matches, with the one under the highlight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    matches: Vec<&'static CommandInfo>,
    positions: Vec<Vec<usize>>,
    tiers: Vec<u8>,
    selected: usize,
    moved: bool,
}

impl Completion {
    /// The list for `draft`, when it is a command name in progress.
    ///
    /// A draft matches while it is one word behind a slash. Ranking is
    /// [`niki_fuzzy`]'s: an exact name first, then a prefix, then a word
    /// inside the name, then a substring, then a subsequence such as `pln`
    /// for `/plan`, then one typo. A command whose alias matches is listed
    /// just below one whose name does.
    ///
    /// A word from a command's summary is the last source: `/totals` finds
    /// `/cost`, whose summary ends in "totals". It is consulted only for
    /// queries of three characters or more and only when the name and every
    /// alias found nothing, so a description hit always ranks below every name
    /// and alias hit. A row found this way highlights nothing, because the
    /// match is in text the row does not draw.
    ///
    /// Among matches of the same quality, a command this person runs often
    /// comes first: the count adds at most forty points, which is less than the
    /// gap between one tier and the next, so a habit never beats a better
    /// match.
    #[must_use]
    pub fn of(draft: &str, usage: &CommandUsage) -> Option<Self> {
        let (matches, positions, tiers) = matching(draft, usage);
        if matches.is_empty() {
            return None;
        }
        Some(Self {
            matches,
            positions,
            tiers,
            selected: 0,
            moved: false,
        })
    }

    /// The commands the list draws.
    #[must_use]
    pub fn commands(&self) -> &[&'static CommandInfo] {
        &self.matches
    }

    /// The character offsets the draft matched in the command at `index`,
    /// for highlighting. Empty when the row matched by alias, or when there is
    /// no such index.
    #[must_use]
    pub fn positions(&self, index: usize) -> &[usize] {
        self.positions.get(index).map_or(&[], Vec::as_slice)
    }

    /// Whether the highlighted row was found by a word of its description
    /// rather than by its name or an alias.
    ///
    /// Enter adopts a name or alias match; it never turns an unknown command
    /// into a different one through a description. Tab takes any highlighted
    /// row.
    #[must_use]
    pub fn selected_by_description(&self) -> bool {
        self.tiers.get(self.selected).is_some_and(|tier| *tier > 0)
    }

    /// The index of the highlighted command.
    #[must_use]
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    /// The highlighted command.
    #[must_use]
    pub fn selected(&self) -> &'static CommandInfo {
        let last = self.matches.len().saturating_sub(1);
        self.matches[self.selected.min(last)]
    }

    /// Whether the person moved the highlight with Up or Down.
    ///
    /// Enter runs a moved highlight; an unmoved one never replaces a command
    /// the person typed in full.
    #[must_use]
    pub fn moved(&self) -> bool {
        self.moved
    }

    /// Move the highlight up one row, stopping at the first.
    pub fn up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
        self.moved = true;
    }

    /// Move the highlight down one row, stopping at the last.
    pub fn down(&mut self) {
        let last = self.matches.len().saturating_sub(1);
        self.selected = (self.selected + 1).min(last);
        self.moved = true;
    }

    /// Put the highlight back on `name` when it is still listed.
    pub fn reselect(&mut self, name: &str) {
        if let Some(index) = self.matches.iter().position(|command| command.name == name) {
            self.selected = index;
        }
    }

    /// What Tab completes to: the highlighted name and a space after it.
    #[must_use]
    pub fn completed(&self) -> String {
        format!("{} ", self.selected().name)
    }
}

fn matching(
    draft: &str,
    usage: &CommandUsage,
) -> (Vec<&'static CommandInfo>, Vec<Vec<usize>>, Vec<u8>) {
    let Some(word) = draft.strip_prefix('/') else {
        return (Vec::new(), Vec::new(), Vec::new());
    };
    if word.chars().any(char::is_whitespace) {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let mut ranked: Vec<(u8, u32, usize, &'static CommandInfo, Vec<usize>)> = Vec::new();
    for (index, command) in COMMANDS.iter().enumerate() {
        let name = command.name.trim_start_matches('/');
        // The list draws the name with its slash, so a position the matcher
        // found in `name` has to shift by the characters the slash occupies
        // before a caller can highlight `command.name`.
        let lead = command.name[..command.name.len() - name.len()]
            .chars()
            .count();
        let by_name = niki_fuzzy::best(word, name);
        let by_alias = command
            .aliases
            .iter()
            .filter_map(|alias| niki_fuzzy::best(word, alias.trim_start_matches('/')))
            .max_by_key(|found| found.score);
        // A name match carries positions for highlighting; an alias match
        // surfaces the command but highlights nothing, because the row draws
        // the name, not the alias. An alias sits just under the name it names.
        let (found, from_name, tier) = match (by_name, by_alias) {
            (Some(name), Some(alias)) if alias.score > name.score => (
                Match {
                    score: alias.score.saturating_sub(50),
                    positions: Vec::new(),
                },
                false,
                0,
            ),
            (Some(name), _) => (name, true, 0),
            (None, Some(alias)) => (
                Match {
                    score: alias.score.saturating_sub(50),
                    positions: Vec::new(),
                },
                false,
                0,
            ),
            (None, None) => match description_match(word, command.summary) {
                Some(found) => (found, false, 1),
                None => continue,
            },
        };
        let positions = if from_name {
            found.positions.iter().map(|at| at + lead).collect()
        } else {
            found.positions
        };
        let score = found
            .score
            .saturating_add(usage_bonus(usage.count(command.name)));
        ranked.push((tier, score, index, command, positions));
    }
    ranked.sort_by(
        |(left_tier, left_score, left_index, _, _),
         (right_tier, right_score, right_index, _, _)| {
            left_tier
                .cmp(right_tier)
                .then_with(|| right_score.cmp(left_score))
                .then_with(|| left_index.cmp(right_index))
        },
    );
    let (tiers, rest): (Vec<u8>, Vec<_>) = ranked
        .into_iter()
        .take(MAX_COMPLETIONS)
        .map(|(tier, _, _, command, positions)| (tier, (command, positions)))
        .unzip();
    let (commands, positions) = rest.into_iter().unzip();
    (commands, positions, tiers)
}

/// The words every summary shares, which would match nearly any query.
const STOP_WORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "of", "to", "for", "in", "on", "with", "by", "it", "its",
    "your", "show", "list", "every",
];

/// The best match for `query` in one word of `summary`, or `None`.
///
/// Below three characters a query is too broad to search descriptions with, and
/// so is a word. The match carries no positions: the row draws the name, not
/// the description the query matched.
fn description_match(query: &str, summary: &str) -> Option<Match> {
    if query.chars().count() < 3 {
        return None;
    }
    summary
        .split_whitespace()
        .filter_map(|word| {
            let word = word
                .trim_matches(|character: char| matches!(character, '.' | ',' | ':' | ';' | '\''));
            if word.chars().count() < 3 || STOP_WORDS.contains(&word.to_ascii_lowercase().as_str())
            {
                return None;
            }
            niki_fuzzy::best(query, word)
        })
        .max_by_key(|found| found.score)
        .map(|found| Match {
            score: found.score,
            positions: Vec::new(),
        })
}

/// Points a command gains from having been run before.
///
/// Eight runs and up all earn the same forty points, which is under the two
/// hundred between one match tier and the next.
fn usage_bonus(count: u32) -> u32 {
    count.min(8) * 5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_from_the_description_finds_the_command() {
        let completion = Completion::of("/totals", &CommandUsage::default()).expect("a list");
        assert_eq!(completion.commands()[0].name, "/cost");
        assert_eq!(completion.completed(), "/cost ");
    }

    #[test]
    fn a_second_description_word_finds_its_own_command() {
        let completion = Completion::of("/clipboard", &CommandUsage::default()).expect("a list");
        let names: Vec<&str> = completion.commands().iter().map(|c| c.name).collect();
        assert!(names.contains(&"/copy"), "{names:?}");
    }

    #[test]
    fn a_name_match_still_comes_before_a_description_match() {
        let completion = Completion::of("/copy", &CommandUsage::default()).expect("a list");
        assert_eq!(completion.commands()[0].name, "/copy");
        assert_eq!(completion.completed(), "/copy ");
    }

    #[test]
    fn an_alias_still_finds_its_command() {
        let completion = Completion::of("/token", &CommandUsage::default()).expect("a list");
        let names: Vec<&str> = completion.commands().iter().map(|c| c.name).collect();
        assert!(names.contains(&"/cost"), "{names:?}");
    }

    #[test]
    fn stop_words_short_words_and_short_queries_match_nothing() {
        let summary = "Show the session's token totals";
        assert!(description_match("show", summary).is_none(), "a stop word");
        assert!(description_match("the", summary).is_none(), "a stop word");
        assert!(description_match("to", summary).is_none(), "a short query");
        assert!(
            description_match("totals", summary).is_some(),
            "a real word still matches"
        );
    }

    #[test]
    fn the_whole_table_still_ranks_for_an_empty_query() {
        let completion = Completion::of("/", &CommandUsage::default()).expect("a list");
        assert_eq!(completion.commands().len(), MAX_COMPLETIONS);
    }

    fn names(draft: &str) -> Vec<&'static str> {
        names_with(draft, &CommandUsage::default())
    }

    fn names_with(draft: &str, usage: &CommandUsage) -> Vec<&'static str> {
        matching(draft, usage)
            .0
            .into_iter()
            .map(|command| command.name)
            .collect()
    }

    #[test]
    fn a_bare_slash_lists_the_commands_in_order() {
        let listed = names("/");
        assert_eq!(listed.len(), MAX_COMPLETIONS);
        let expected: Vec<&'static str> = COMMANDS
            .iter()
            .take(MAX_COMPLETIONS)
            .map(|command| command.name)
            .collect();
        assert_eq!(listed, expected, "the menu follows the command table");
    }

    #[test]
    fn a_prefix_beats_a_substring() {
        let listed = names("/co");
        let position = |name: &str| listed.iter().position(|entry| *entry == name);
        let compact = position("/compact").expect("compact matches");
        let context = position("/context").expect("context matches");
        assert!(compact < context);
    }

    #[test]
    fn a_command_you_run_rises_above_a_better_but_untouched_match() {
        let plain = names("/t");
        let plain_first = plain.first().copied();

        let mut usage = CommandUsage::default();
        for _ in 0..8 {
            usage.record("/threads");
        }
        let ranked = names_with("/t", &usage);
        assert_eq!(ranked.first(), Some(&"/threads"), "{ranked:?}");
        assert_ne!(plain_first, Some("/threads"), "the baseline");

        let mut usage = CommandUsage::default();
        for _ in 0..40 {
            usage.record("/context-doctor");
        }
        assert_eq!(
            names_with("/doc", &usage).first(),
            Some(&"/docs"),
            "a habit never crosses a match tier"
        );
    }

    #[test]
    fn a_subsequence_reaches_the_command_without_the_vowels() {
        assert!(names("/cmpct").contains(&"/compact"));
        assert!(names("/thrd").contains(&"/threads"));
        assert!(names("/mdl").contains(&"/model"));
    }

    #[test]
    fn an_unrelated_word_matches_nothing() {
        assert!(names("/zzzz").is_empty());
    }

    #[test]
    fn whitespace_ends_the_command_name() {
        assert!(names("/clear now").is_empty());
    }

    #[test]
    fn a_typo_still_reaches_the_command() {
        assert!(names("/hlep").contains(&"/help"), "a transposition");
        assert!(names("/hxlp").contains(&"/help"), "a substitution");
        assert!(names("/helps").contains(&"/help"), "an extra character");
    }

    #[test]
    fn an_alias_lists_the_command_it_names() {
        // `/auth` is an alias of `/connect`; the row drawn is still `/connect`.
        assert!(names("/auth").contains(&"/connect"));
        assert!(names("/q").contains(&"/quit"));
    }

    #[test]
    fn a_name_match_highlights_inside_the_name() {
        let completion = Completion::of("/cmpct", &CommandUsage::default()).expect("matches");
        let index = completion
            .commands()
            .iter()
            .position(|command| command.name == "/compact")
            .expect("compact is listed");
        let positions = completion.positions(index);
        // c(1) o m(3) p(4) a c(6) t(7) — the `o` and `a` are skipped.
        assert_eq!(positions, &[1, 3, 4, 6, 7], "c m p c t inside /compact");
        assert!(positions.iter().all(|at| *at < "/compact".chars().count()));
    }

    #[test]
    fn an_alias_match_highlights_nothing() {
        let completion = Completion::of("/auth", &CommandUsage::default()).expect("matches");
        let index = completion
            .commands()
            .iter()
            .position(|command| command.name == "/connect")
            .expect("connect is listed");
        assert!(completion.positions(index).is_empty());
    }

    #[test]
    fn the_highlight_survives_a_narrower_query() {
        let mut completion = Completion::of("/co", &CommandUsage::default()).expect("matches");
        completion.down();
        let picked = completion.selected().name;
        let mut refined = Completion::of("/con", &CommandUsage::default()).expect("matches");
        refined.reselect(picked);
        if refined
            .commands()
            .iter()
            .any(|command| command.name == picked)
        {
            assert_eq!(refined.selected().name, picked);
        }
    }
}
