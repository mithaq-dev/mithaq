//! (kernel) The difference way: a premise that reads one record by its key and bounds differences
//! of its fields, the call's values and constants (`x - y <= c`; a product only of two factors
//! constant for the request), of a kind no record of which leaves, is kept by every allowed write
//! when no values meet the premise before, the writes' motions, and the premise failing after.
//! Decided by the kernel's negative-cycle check (`kernel/src/protect/free/difference.rs`,
//! `infeasible` and `decide_kept`, here without steps), ported as it is: the tightest bound of each
//! pair gathered, the variables eliminated in order, a variable bounding itself below zero at its
//! turn is a negative cycle. The kernel's way (`ways::arithmetic::differences_kept_by_changes`) is
//! the theorem; this is its check.

/// How a term may move under every allowed write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Fixed,
    Up,
    Down,
    Free,
}

impl Motion {
    pub fn and(self, o: Motion) -> Motion {
        match (self, o) {
            (Motion::Fixed, m) | (m, Motion::Fixed) => m,
            (a, b) if a == b => a,
            _ => Motion::Free,
        }
    }
}

/// A bound of a premise: atom `x` less atom `y` is at most `c`; atom 0 is zero, atom `a > 0` is
/// term `a - 1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Diff {
    pub x: usize,
    pub y: usize,
    pub c: i64,
}

struct Bound {
    x: usize,
    y: usize,
    c: i128,
}

/// No values of the `n` variables meet every bound.
fn infeasible(n: usize, bs: &[Bound]) -> bool {
    let mut t: Vec<Vec<Option<i128>>> = vec![vec![None; n]; n];
    for b in bs {
        let e = &mut t[b.x][b.y];
        *e = Some(e.map_or(b.c, |c| c.min(b.c)));
    }
    for k in 0..n {
        if t[k][k].is_some_and(|c| c < 0) {
            return true;
        }
        for x in k + 1..n {
            let Some(a) = t[x][k] else { continue };
            for y in k + 1..n {
                if let Some(b) = t[k][y] {
                    let e = &mut t[x][y];
                    *e = Some(e.map_or(a + b, |c| c.min(a + b)));
                }
            }
        }
    }
    false
}

/// The premise `p` over terms moving as `motions` is kept: for each of its bounds, no values meet
/// the premise before, the motions, and that bound failing after.
pub fn decide_kept(motions: &[Motion], p: &[Diff]) -> bool {
    let n = 2 * motions.len() + 1;
    let before = |a: usize| if a == 0 { 0 } else { 2 * a - 1 };
    let after = |a: usize| if a == 0 { 0 } else { 2 * a };
    let mut base: Vec<Bound> = p.iter().map(|d| Bound { x: before(d.x), y: before(d.y), c: d.c as i128 }).collect();
    for (i, m) in motions.iter().enumerate() {
        let (o, nw) = (2 * i + 1, 2 * i + 2);
        if matches!(m, Motion::Fixed | Motion::Up) {
            base.push(Bound { x: o, y: nw, c: 0 });
        }
        if matches!(m, Motion::Fixed | Motion::Down) {
            base.push(Bound { x: nw, y: o, c: 0 });
        }
    }
    p.iter().all(|d| {
        let mut bs: Vec<Bound> = base.iter().map(|b| Bound { x: b.x, y: b.y, c: b.c }).collect();
        bs.push(Bound { x: after(d.y), y: after(d.x), c: -(d.c as i128) - 1 });
        infeasible(n, &bs)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // the kernel's cases (`kernel/cases/src/case/differences.rs`), without steps
    #[test]
    fn the_kernels_cases() {
        // balance - amount >= 0, i.e. amount - balance <= 0: balance only raised, amount the call's
        let cover = [Diff { x: 2, y: 1, c: 0 }];
        assert!(decide_kept(&[Motion::Up, Motion::Fixed], &cover));
        assert!(!decide_kept(&[Motion::Free, Motion::Fixed], &cover));
        assert!(!decide_kept(&[Motion::Down, Motion::Fixed], &cover));
        // used < share (used - share <= -1) under takes (+1): refused; used unmoved: kept
        let room = [Diff { x: 1, y: 2, c: -1 }];
        assert!(!decide_kept(&[Motion::Up, Motion::Fixed], &room));
        assert!(decide_kept(&[Motion::Down, Motion::Fixed], &room));
        // count <= cap, the count raised unchecked: refused
        assert!(!decide_kept(&[Motion::Up, Motion::Fixed], &[Diff { x: 1, y: 2, c: 0 }]));
        // an equality of a field and a value: kept only fixed
        let eq = [Diff { x: 1, y: 0, c: 5 }, Diff { x: 0, y: 1, c: -5 }];
        assert!(decide_kept(&[Motion::Fixed], &eq));
        assert!(!decide_kept(&[Motion::Up], &eq));
    }
}
