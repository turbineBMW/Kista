//! Rubber-band selection: which items a dragged rectangle touches.
//!
//! Coordinates are in the view's content space (0,0 is the top left of the first row, before
//! scrolling), so the band keeps its start while the view scrolls under it.

/// How the view lays out its items, matching `Pane`'s list rows and grid tiles.
#[derive(Clone, Copy, Debug)]
pub enum Layout {
    /// One item per row, `row` tall, with an 8px gutter on each side of `width`.
    List { row: f32, width: f32 },
    /// `cols` tiles of `w` × `h` per row, with 8px around and between them.
    Grid { cols: usize, w: f32, h: f32 },
}

/// Space around and between items (the views' `px_2`, `pt_2` and `gap_2`).
const GAP: f32 = 8.;

/// The positions (indices into what's shown) of the items the rectangle from `a` to `b` touches,
/// in order.
pub fn hits(layout: Layout, count: usize, a: (f32, f32), b: (f32, f32)) -> Vec<usize> {
    let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
    let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
    let overlaps = |lo: f32, hi: f32, start: f32, len: f32| lo < start + len && hi > start;
    match layout {
        Layout::List { row, width } => {
            if row <= 0. || !overlaps(x0, x1, GAP, width - 2. * GAP) || y1 <= 0. {
                return Vec::new();
            }
            let first = (y0.max(0.) / row).floor() as usize;
            let last = ((y1 / row).ceil() as usize).min(count);
            (first..last).collect()
        }
        Layout::Grid { cols, w, h } => {
            let cols = cols.max(1);
            let pitch = h + GAP;
            if y1 <= 0. || pitch <= 0. {
                return Vec::new();
            }
            let rows = count.div_ceil(cols);
            let first = (y0.max(0.) / pitch).floor() as usize;
            let last = ((y1 / pitch).ceil() as usize).min(rows);
            let mut out = Vec::new();
            for r in first..last {
                if !overlaps(y0, y1, r as f32 * pitch + GAP, h) {
                    continue;
                }
                for c in 0..cols {
                    let pos = r * cols + c;
                    if pos < count && overlaps(x0, x1, GAP + c as f32 * (w + GAP), w) {
                        out.push(pos);
                    }
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: Layout = Layout::List { row: 36., width: 600. };
    const GRID: Layout = Layout::Grid { cols: 4, w: 104., h: 154. };

    #[test]
    fn list_rows_under_the_band() {
        assert_eq!(hits(LIST, 10, (100., 10.), (200., 80.)), vec![0, 1, 2]);
        // Dragged upwards from below the last row.
        assert_eq!(hits(LIST, 10, (300., 1000.), (300., 330.)), vec![9]);
        // Exactly on a boundary touches only the row it's inside.
        assert_eq!(hits(LIST, 10, (100., 36.), (100., 71.)), vec![1]);
    }

    #[test]
    fn list_gutters_select_nothing() {
        assert!(hits(LIST, 10, (1., 10.), (7., 200.)).is_empty());
        assert!(hits(LIST, 10, (593., 10.), (599., 200.)).is_empty());
        assert!(hits(LIST, 0, (100., 10.), (200., 80.)).is_empty());
    }

    #[test]
    fn grid_tiles_under_the_band() {
        // The first two tiles of the first row.
        assert_eq!(hits(GRID, 10, (20., 20.), (130., 40.)), vec![0, 1]);
        // A column across two rows.
        assert_eq!(hits(GRID, 10, (240., 100.), (250., 200.)), vec![2, 6]);
        // The last row is short: no tile past the end.
        assert_eq!(hits(GRID, 10, (0., 330.), (480., 400.)), vec![8, 9]);
    }

    #[test]
    fn grid_gaps_select_nothing() {
        // Between columns 0 and 1 (x 112..120) and between rows (y 162..170).
        assert!(hits(GRID, 10, (113., 20.), (119., 100.)).is_empty());
        assert!(hits(GRID, 10, (20., 163.), (400., 169.)).is_empty());
    }
}
