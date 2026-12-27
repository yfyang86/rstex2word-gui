//! Shared LCS diff opcodes — extracted from livepreview (which keeps using
//! it for chunk splicing) so the three-way merge (merge.rs) and the snapshot
//! diff endpoint speak the same opcode shape: `(tag, i1, i2, j1, j2)` with
//! tag 0=equal, 1=replace, 2=delete, 3=insert (difflib-shaped).

/// LCS opcodes over `old`/`new`. O(n·m); inputs are line/hash-sized vectors.
pub fn diff_opcodes(old: &[String], new: &[String]) -> Vec<(u8, usize, usize, usize, usize)> {
    let n = old.len();
    let m = new.len();
    let mut lcs = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if old[i] == new[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut raw: Vec<(u8, usize, usize, usize, usize)> = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if old[i] == new[j] {
            let (si, sj) = (i, j);
            while i < n && j < m && old[i] == new[j] {
                i += 1;
                j += 1;
            }
            raw.push((0, si, i, sj, j));
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            let si = i;
            while i < n && old[i] != new[j] && lcs[i + 1][j] >= lcs[i][j + 1] {
                i += 1;
            }
            if i == si {
                i += 1;
            }
            raw.push((2, si, i, j, j));
        } else {
            let sj = j;
            while j < m && old[i] != new[j] && lcs[i][j + 1] > lcs[i + 1][j] {
                j += 1;
            }
            if j == sj {
                j += 1;
            }
            raw.push((3, i, i, sj, j));
        }
    }
    if i < n {
        raw.push((2, i, n, m, m));
    }
    if j < m {
        raw.push((3, n, n, j, m));
    }
    // coalesce runs; merge adjacent delete+insert into replace
    let mut ops: Vec<(u8, usize, usize, usize, usize)> = Vec::new();
    for op in raw {
        if let Some(last) = ops.last_mut() {
            let (lt, li1, li2, lj1, lj2) = *last;
            let (t, i1, i2, j1, j2) = op;
            if (lt == 2 && t == 3) || (lt == 3 && t == 2) {
                *last = (1, li1.min(i1), li2.max(i2), lj1.min(j1), lj2.max(j2));
                continue;
            }
            if lt == t && li2 == i1 && lj2 == j1 {
                *last = (lt, li1, i2, lj1, j2);
                continue;
            }
        }
        ops.push(op);
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn opcode_shapes() {
        let a = v(&["a", "b", "c"]);
        let b = v(&["a", "x", "c"]);
        let ops = diff_opcodes(&a, &b);
        assert_eq!(ops[0], (0, 0, 1, 0, 1));
        assert_eq!(ops[1], (1, 1, 2, 1, 2));
        assert_eq!(ops[2], (0, 2, 3, 2, 3));

        let ops2 = diff_opcodes(&a, &v(&["a", "b", "c", "d"]));
        assert_eq!(ops2.last().unwrap().0, 3, "pure insert at the end");
    }
}
