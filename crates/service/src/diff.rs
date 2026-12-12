//! Hirschberg's LCS reconstruction keeps scratch space linear in the line count.
use crate::{DiffHunk, DiffLine, SummaryCandidate};

const CONTEXT: usize = 3;

fn lengths<'a>(
    left: impl Iterator<Item = &'a &'a str>,
    right: impl ExactSizeIterator<Item = &'a &'a str> + Clone,
) -> Vec<usize> {
    let mut row = vec![0; right.len() + 1];
    for a in left {
        let mut diagonal = 0;
        for (j, b) in right.clone().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if a == b {
                diagonal + 1
            } else {
                above.max(row[j])
            };
            diagonal = above;
        }
    }
    row
}

fn matches(a: &[&str], b: &[&str], i: usize, j: usize, out: &mut Vec<(usize, usize)>) {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    out.extend((0..prefix).map(|k| (i + k, j + k)));
    let (a, b) = (&a[prefix..], &b[prefix..]);
    let (i, j) = (i + prefix, j + prefix);
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a, b) = (&a[..a.len() - suffix], &b[..b.len() - suffix]);
    if a.len() == 1 {
        if let Some(k) = b.iter().position(|x| *x == a[0]) {
            out.push((i, j + k));
        }
    } else if !a.is_empty() && !b.is_empty() {
        let mid = a.len() / 2;
        let split = {
            let front = lengths(a[..mid].iter(), b.iter());
            let back = lengths(a[mid..].iter().rev(), b.iter().rev());
            (0..=b.len())
                .max_by_key(|&k| front[k] + back[b.len() - k])
                .unwrap()
        };
        matches(&a[..mid], &b[..split], i, j, out);
        matches(&a[mid..], &b[split..], i + mid, j + split, out);
    }
    out.extend((0..suffix).map(|k| (i + a.len() + k, j + b.len() + k)));
}

/// Also used by the merged document so shared personal lines appear just once.
pub(crate) fn edit_script(base: &str, theirs: &str) -> Vec<DiffLine> {
    let a: Vec<_> = base.lines().collect();
    let b: Vec<_> = theirs.lines().collect();
    let mut common = Vec::new();
    matches(&a, &b, 0, 0, &mut common);
    let mut lines = Vec::new();
    let (mut i, mut j) = (0, 0);
    for (x, y) in common.into_iter().chain([(a.len(), b.len())]) {
        lines.extend(a[i..x].iter().map(|s| DiffLine::Removed((*s).into())));
        lines.extend(b[j..y].iter().map(|s| DiffLine::Added((*s).into())));
        if x < a.len() {
            lines.push(DiffLine::Unchanged(a[x].into()));
        }
        (i, j) = (x + 1, y + 1);
    }
    lines
}

/// Adjacent context windows coalesce. Gaps between hunks are unchanged lines.
pub fn diff_text(base: &str, theirs: &str) -> Vec<DiffHunk> {
    let lines = edit_script(base, theirs);
    let mut hunks: Vec<DiffHunk> = Vec::new();
    let (mut old, mut new, mut end) = (1, 1, 0);
    for (index, line) in lines.iter().enumerate() {
        if !matches!(line, DiffLine::Unchanged(_)) {
            let start = index.saturating_sub(CONTEXT);
            if hunks.is_empty() || start > end {
                let before = index - start;
                hunks.push(DiffHunk {
                    old_start: old - before,
                    new_start: new - before,
                    lines: Vec::new(),
                });
                end = start;
            }
            let next = (index + CONTEXT + 1).min(lines.len());
            hunks
                .last_mut()
                .unwrap()
                .lines
                .extend_from_slice(&lines[end..next]);
            end = next;
        }
        old += usize::from(!matches!(line, DiffLine::Added(_)));
        new += usize::from(!matches!(line, DiffLine::Removed(_)));
    }
    hunks
}

impl SummaryCandidate {
    pub fn new(template_id: String, current_text: String, candidate_text: String) -> Self {
        let diff_hunks = diff_text(&current_text, &candidate_text);
        Self {
            template_id,
            current_text,
            candidate_text,
            diff_hunks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserted_paragraph_does_not_replace_following_lines() {
        let hunks = diff_text("а\n\nб\nв", "а\n\nабзац\n\nб\nв");
        assert_eq!(hunks.len(), 1);
        assert_eq!(
            hunks[0]
                .lines
                .iter()
                .filter(|l| matches!(l, DiffLine::Added(_)))
                .count(),
            2
        );
        assert!(
            !hunks[0]
                .lines
                .iter()
                .any(|l| matches!(l, DiffLine::Removed(_)))
        );
        assert!(diff_text("а\r\nб", "а\nб").is_empty());
    }

    #[test]
    fn collapse_only_long_runs_and_track_both_coordinates() {
        let middle = (0..15)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let hunks = diff_text(&middle, &format!("x\n{middle}\ny"));
        assert_eq!(hunks.len(), 2);
        assert_eq!((hunks[1].old_start, hunks[1].new_start), (13, 14));
        assert_eq!(hunks[0].lines.len(), 4);
        assert_eq!(hunks[1].lines.len(), 4);
        assert_eq!(
            diff_text("1\n2\n3\n4\n5\n6", "x\n1\n2\n3\n4\n5\n6\ny").len(),
            1
        );
    }

    #[test]
    fn shortest_edit_script_with_repeats_and_empty_inputs() {
        for (a, b, changes) in [
            ("", "", 0),
            ("", "a", 1),
            ("x", "", 1),
            ("a\nb\na\nc", "b\na\nx\nc", 2),
            ("a\nb\nc", "c\nb\na", 4),
            ("a\nb", "x\ny", 4),
        ] {
            let edits = edit_script(a, b);
            assert_eq!(
                edits
                    .iter()
                    .filter(|l| !matches!(l, DiffLine::Unchanged(_)))
                    .count(),
                changes
            );
            let old: Vec<_> = edits
                .iter()
                .filter_map(|l| match l {
                    DiffLine::Unchanged(s) | DiffLine::Removed(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            let new: Vec<_> = edits
                .iter()
                .filter_map(|l| match l {
                    DiffLine::Unchanged(s) | DiffLine::Added(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(old.join("\n"), a);
            assert_eq!(new.join("\n"), b);
        }
    }
}
