//! Line-level three-way merge (Sprints/S2) over [`crate::diffutil`]
//! opcodes. Disjoint edits merge automatically; identical edits collapse;
//! overlapping different edits are a conflict — the caller then offers the
//! user the keep-mine / use-library choice (no inline markers by design).

use crate::diffutil::diff_opcodes;

pub struct ConflictHunk {
    /// Base line range [b1, b2) the fight is over.
    pub base: (usize, usize),
    pub ours: Vec<String>,
    pub theirs: Vec<String>,
}

pub enum Merge3 {
    Merged(String),
    Conflict(Vec<ConflictHunk>),
}

struct Edit {
    b1: usize,
    b2: usize,
    lines: Vec<String>,
    side: u8, // 1 = ours, 2 = theirs
}

fn edits(base: &[String], other: &[String], side: u8) -> Vec<Edit> {
    diff_opcodes(base, other)
        .into_iter()
        .filter(|(t, ..)| *t != 0)
        .map(|(_, i1, i2, j1, j2)| Edit {
            b1: i1,
            b2: i2,
            lines: other[j1..j2].to_vec(),
            side,
        })
        .collect()
}

fn split_lines(s: &str) -> Vec<String> {
    let mut v: Vec<String> = s.split('\n').map(str::to_string).collect();
    // a trailing newline produces an empty last element; drop it, re-add on join
    if v.last().map(String::is_empty).unwrap_or(false) {
        v.pop();
    }
    v
}

fn join_lines(v: &[String]) -> String {
    let mut s = v.join("\n");
    if !s.is_empty() {
        s.push('\n');
    }
    s
}

/// Three-way merge of whole texts (all newline-terminated).
pub fn merge3(base: &str, ours: &str, theirs: &str) -> Merge3 {
    let b = split_lines(base);
    let o = split_lines(ours);
    let t = split_lines(theirs);
    let mut all = edits(&b, &o, 1);
    all.extend(edits(&b, &t, 2));
    all.sort_by(|x, y| x.b1.cmp(&y.b1).then(x.side.cmp(&y.side)));

    let mut out: Vec<String> = Vec::new();
    let mut pos = 0usize; // next unemitted base line
    let mut conflicts: Vec<ConflictHunk> = Vec::new();
    let mut i = 0usize;
    while i < all.len() {
        // grow a group of transitively overlapping edits
        let mut end = all[i].b2.max(all[i].b1 + 1);
        let mut j = i + 1;
        while j < all.len() && all[j].b1 < end {
            end = end.max(all[j].b2.max(all[j].b1 + 1));
            j += 1;
        }
        let group = &all[i..j];
        // emit the untouched base lines before the group
        let start = group[0].b1.min(b.len());
        out.extend_from_slice(&b[pos..start]);
        let sides: Vec<&Edit> = group.iter().collect();
        let identical = sides
            .windows(2)
            .all(|w| w[0].b1 == w[1].b1 && w[0].b2 == w[1].b2 && w[0].lines == w[1].lines);
        if identical {
            out.extend_from_slice(&sides[0].lines);
        } else if sides.iter().all(|e| e.side == 1) {
            // only ours edited this region (multiple disjoint ours edits
            // can't group — a group is single-side when theirs stayed out)
            for e in sides {
                out.extend_from_slice(&e.lines);
            }
        } else if sides.iter().all(|e| e.side == 2) {
            for e in sides {
                out.extend_from_slice(&e.lines);
            }
        } else {
            conflicts.push(ConflictHunk {
                base: (group[0].b1, group.last().unwrap().b2),
                ours: sides
                    .iter()
                    .filter(|e| e.side == 1)
                    .flat_map(|e| e.lines.clone().into_iter().collect::<Vec<_>>())
                    .collect(),
                theirs: sides
                    .iter()
                    .filter(|e| e.side == 2)
                    .flat_map(|e| e.lines.clone().into_iter().collect::<Vec<_>>())
                    .collect(),
            });
        }
        pos = group.last().unwrap().b2.min(b.len());
        i = j;
    }
    out.extend_from_slice(&b[pos.min(b.len())..]);
    if conflicts.is_empty() {
        Merge3::Merged(join_lines(&out))
    } else {
        Merge3::Conflict(conflicts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disjoint_edits_merge() {
        let base = "l1\nl2\nl3\nl4\n";
        let ours = "l1-edited\nl2\nl3\nl4\n";
        let theirs = "l1\nl2\nl3\nl4-edited\n";
        match merge3(base, ours, theirs) {
            Merge3::Merged(m) => assert_eq!(m, "l1-edited\nl2\nl3\nl4-edited\n"),
            _ => panic!("expected clean merge"),
        }
    }

    #[test]
    fn insertions_at_different_spots_merge() {
        let base = "a\nb\n";
        let ours = "a\nX\nb\n";
        let theirs = "a\nb\nY\n";
        match merge3(base, ours, theirs) {
            Merge3::Merged(m) => assert_eq!(m, "a\nX\nb\nY\n"),
            _ => panic!("expected clean merge"),
        }
    }

    #[test]
    fn identical_edits_collapse() {
        let base = "a\nb\n";
        let same = "a\nB!\n";
        match merge3(base, same, same) {
            Merge3::Merged(m) => assert_eq!(m, same),
            _ => panic!("expected collapse"),
        }
    }

    #[test]
    fn same_line_different_content_conflicts() {
        let base = "keep\nfight over me\nend\n";
        let ours = "keep\nours version\nend\n";
        let theirs = "keep\ntheirs version\nend\n";
        match merge3(base, ours, theirs) {
            Merge3::Conflict(cs) => {
                assert_eq!(cs.len(), 1);
                assert_eq!(cs[0].ours, vec!["ours version".to_string()]);
                assert_eq!(cs[0].theirs, vec!["theirs version".to_string()]);
            }
            _ => panic!("expected conflict"),
        }
    }

    #[test]
    fn one_side_unchanged_takes_the_other() {
        let base = "a\nb\nc\n";
        let theirs = "a\nCHANGED\nc\n";
        match merge3(base, base, theirs) {
            Merge3::Merged(m) => assert_eq!(m, theirs),
            _ => panic!("expected theirs"),
        }
    }
}
