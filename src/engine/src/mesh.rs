//! Flat coloured blocks of a 16x16x16 section as few rectangles: the faces
//! of one side, height and colour that touch are merged.

/// The sides of a block in the game's order: down, up, north, south, west, east.
pub const SIDES: [[i32; 3]; 6] = [[0, -1, 0], [0, 1, 0], [0, 0, -1], [0, 0, 1], [-1, 0, 0], [1, 0, 0]];

/// A rectangle of block faces: the side they face, and the box of the blocks
/// they are on (`hi` past the last one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Face {
    pub side: usize,
    pub lo: [u8; 3],
    pub hi: [u8; 3],
    pub color: u32,
}

/// The faces of a section, merged; `color` answers a block's colour on a
/// side, or None where no face shows.
pub fn merge(color: impl Fn([usize; 3], usize) -> Option<u32>) -> Vec<Face> {
    let mut out = Vec::new();
    for (side, normal) in SIDES.iter().enumerate() {
        let axis = normal.iter().position(|&n| n != 0).unwrap_or(0);
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        for depth in 0..16 {
            let mut mask = [[None; 16]; 16];
            for (b, row) in mask.iter_mut().enumerate() {
                for (a, cell) in row.iter_mut().enumerate() {
                    let mut p = [0; 3];
                    (p[axis], p[u], p[v]) = (depth, a, b);
                    *cell = color(p, side);
                }
            }
            for b in 0..16 {
                let mut a = 0;
                while a < 16 {
                    let Some(c) = mask[b][a] else {
                        a += 1;
                        continue;
                    };
                    let width = mask[b][a..].iter().take_while(|&&m| m == Some(c)).count();
                    let height = mask[b..].iter().take_while(|row| row[a..a + width].iter().all(|&m| m == Some(c))).count();
                    for row in &mut mask[b..b + height] {
                        row[a..a + width].fill(None);
                    }
                    let (mut lo, mut hi) = ([0; 3], [0; 3]);
                    (lo[axis], lo[u], lo[v]) = (depth as u8, a as u8, b as u8);
                    (hi[axis], hi[u], hi[v]) = (depth as u8 + 1, (a + width) as u8, (b + height) as u8);
                    out.push(Face { side, lo, hi, color: c });
                    a += width;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn a_box_is_six_rectangles() {
        let inside = |p: [i32; 3]| p[0] >= 0 && p[0] < 5 && p[1] >= 0 && p[1] < 16 && p[2] >= 2 && p[2] < 4;
        let faces = merge(|p, side| {
            let p = p.map(|v| v as i32);
            let n: [i32; 3] = std::array::from_fn(|i| p[i] + SIDES[side][i]);
            (inside(p) && !inside(n)).then_some(1)
        });
        assert_eq!(faces.len(), 6);
        assert!(faces.contains(&Face { side: 1, lo: [0, 15, 2], hi: [5, 16, 4], color: 1 }));
        assert!(faces.contains(&Face { side: 4, lo: [0, 0, 2], hi: [1, 16, 4], color: 1 }));
    }

    #[test]
    fn every_face_is_covered_once_in_its_own_colour() {
        let color = |p: [usize; 3], side: usize| {
            let h = (p[0] * 7 + p[1] * 13 + p[2] * 5 + side) % 6;
            (h > 1).then_some(h as u32 / 2)
        };
        let mut seen = HashSet::new();
        for f in merge(color) {
            for x in f.lo[0]..f.hi[0] {
                for y in f.lo[1]..f.hi[1] {
                    for z in f.lo[2]..f.hi[2] {
                        let p = [x, y, z].map(usize::from);
                        assert_eq!(color(p, f.side), Some(f.color));
                        assert!(seen.insert((p, f.side)));
                    }
                }
            }
        }
        let shown = (0..6 * 4096).filter(|i| color([i % 16, i / 16 % 16, i / 256 % 16], i / 4096).is_some()).count();
        assert_eq!(seen.len(), shown);
    }
}
