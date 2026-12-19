//! Finds the pull request references in dictated text and cuts it where each one ends.

/// Text cut after each `PR #<n>` or `pull request #<n>`: every lead ends with its reference.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Cut<'a> {
    pub(super) leads: Vec<(&'a str, u32)>,
    pub(super) rest: &'a str,
}

/// Cuts `text` after each pull request reference. A reference is `#` and a number above zero,
/// right after the whole word `PR` or the words `pull request` and one space, ignoring case, and
/// not followed by a letter, digit, `_` or `-`, which would make it a different token.
pub(super) fn cut(text: &str) -> Cut<'_> {
    let mut leads = Vec::new();
    let mut start = 0;
    for (hash, _) in text.match_indices('#') {
        if hash < start || !after_pull_request(&text[..hash]) {
            continue;
        }
        let digits = text[hash + 1..]
            .find(|c: char| !c.is_ascii_digit())
            .map_or(text.len(), |end| hash + 1 + end);
        let joined = text[digits..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-'));
        let Ok(number) = text[hash + 1..digits].parse::<u32>() else {
            continue;
        };
        if number == 0 || joined {
            continue;
        }
        leads.push((&text[start..digits], number));
        start = digits;
    }
    Cut {
        leads,
        rest: &text[start..],
    }
}

fn after_pull_request(before: &str) -> bool {
    let Some(before) = before.strip_suffix(' ') else {
        return false;
    };
    ["pr", "pull request"].iter().any(|words| {
        before.len() >= words.len()
            && before.is_char_boundary(before.len() - words.len())
            && before[before.len() - words.len()..].eq_ignore_ascii_case(words)
            && !before[..before.len() - words.len()]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_pull_request_number_ends_a_lead() {
        for (text, leads, rest) in [
            (
                "look at PR #1114 please",
                &[("look at PR #1114", 1114)][..],
                " please",
            ),
            ("pull request #7.", &[("pull request #7", 7)], "."),
            (
                "Pr #3 and PULL REQUEST #4",
                &[("Pr #3", 3), (" and PULL REQUEST #4", 4)],
                "",
            ),
            ("PR #1114", &[("PR #1114", 1114)], ""),
            ("see #12 and issue #5", &[], "see #12 and issue #5"),
            (
                "SPR #12 and PR#12 and PR  #12",
                &[],
                "SPR #12 and PR#12 and PR  #12",
            ),
            (
                "PR #12abc, PR #12-3, PR #0, PR #",
                &[],
                "PR #12abc, PR #12-3, PR #0, PR #",
            ),
            ("PR #99999999999", &[], "PR #99999999999"),
            ("über PR #5", &[("über PR #5", 5)], ""),
        ] {
            assert_eq!(
                cut(text),
                Cut {
                    leads: leads.to_vec(),
                    rest
                },
                "{text:?}"
            );
        }
    }
}
