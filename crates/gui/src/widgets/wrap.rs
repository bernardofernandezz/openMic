//! Flowing layouts `GtkFlowBox` cannot do: pills of their natural width,
//! equal-width cards whose rows have independent heights, and columns of
//! cards that each keep their own height.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk4 as gtk;
use std::cell::Cell;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Flow {
    /// Children keep their natural width, like words in a paragraph.
    #[default]
    Natural,
    /// As many equal columns of at least this width as fit.
    Columns { min: i32, most: i32 },
    /// Like `Columns`, but every child keeps its own height: child `i` goes
    /// to column `i % n` and stacks under the one before it, so growing one
    /// card only pushes down its own column.
    Masonry { min: i32, most: i32 },
}

/// Break items of the given widths into lines: the index range of each.
fn lines(widths: &[i32], available: i32, gap: i32) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut used) = (0, 0);
    for (i, w) in widths.iter().enumerate() {
        if i > start && used + gap + w > available {
            out.push(start..i);
            (start, used) = (i, *w);
        } else {
            used += if i > start { gap + w } else { *w };
        }
    }
    if start < widths.len() {
        out.push(start..widths.len());
    }
    out
}

fn columns(available: i32, min: i32, most: i32, gap: i32) -> i32 {
    ((available + gap) / (min + gap)).clamp(1, most.max(1))
}

/// Round-robin columns: the `(column, y)` of each child of the given
/// heights, and the height of the tallest column.
fn masonry(heights: &[i32], n: usize, gap: i32) -> (Vec<(usize, i32)>, i32) {
    let n = n.max(1);
    let mut bottoms = vec![0; n];
    let mut used = vec![false; n];
    let places = heights
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let col = i % n;
            let y = if used[col] { bottoms[col] + gap } else { 0 };
            (bottoms[col], used[col]) = (y + h, true);
            (col, y)
        })
        .collect();
    (places, bottoms.into_iter().max().unwrap_or(0))
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct WrapLayout {
        pub flow: Cell<Flow>,
        pub gap: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WrapLayout {
        const NAME: &'static str = "OpenMicWrapLayout";
        type Type = super::WrapLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for WrapLayout {}

    impl LayoutManagerImpl for WrapLayout {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self,
            w: &gtk::Widget,
            o: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let children = children(w);
            let gap = self.gap.get();
            if o == gtk::Orientation::Horizontal {
                let sizes = children.iter().map(|c| c.measure(o, -1));
                let min = sizes.clone().map(|s| s.0).max().unwrap_or(0);
                let natural = match self.flow.get() {
                    Flow::Natural => sizes.map(|s| s.1 + gap).sum::<i32>() - gap,
                    Flow::Columns { min, .. } | Flow::Masonry { min, .. } => min,
                };
                return (min, natural.max(min), -1, -1);
            }
            // Without a width GTK wants the height at the narrowest one.
            let width = match (for_size, self.flow.get()) {
                (w, _) if w >= 0 => w,
                (_, Flow::Columns { min, .. } | Flow::Masonry { min, .. }) => min,
                (_, Flow::Natural) => i32::MAX / 4,
            };
            let h = self.place(&children, width, |_, _, _, _, _| {});
            (h, h, -1, -1)
        }

        fn allocate(&self, w: &gtk::Widget, width: i32, _: i32, _: i32) {
            self.place(&children(w), width, |c, x, y, w, h| {
                c.size_allocate(&gtk::Allocation::new(x, y, w, h), -1);
            });
        }
    }

    impl WrapLayout {
        /// Returns the total height.
        fn place(
            &self,
            children: &[gtk::Widget],
            width: i32,
            put: impl Fn(&gtk::Widget, i32, i32, i32, i32),
        ) -> i32 {
            let gap = self.gap.get();
            if let Flow::Masonry { min, most } = self.flow.get() {
                let n = columns(width, min, most, gap);
                let each = (width - gap * (n - 1)) / n;
                let heights: Vec<i32> = children
                    .iter()
                    .map(|c| c.measure(gtk::Orientation::Vertical, each).1)
                    .collect();
                let (places, total) = masonry(&heights, n as usize, gap);
                for ((c, (col, y)), h) in children.iter().zip(places).zip(heights) {
                    put(c, col as i32 * (each + gap), y, each, h);
                }
                return total;
            }
            let (widths, rows) = match self.flow.get() {
                Flow::Natural => {
                    let widths: Vec<i32> = children
                        .iter()
                        .map(|c| {
                            let (min, natural, ..) = c.measure(gtk::Orientation::Horizontal, -1);
                            natural.min(width).max(min)
                        })
                        .collect();
                    let rows = lines(&widths, width, gap);
                    (widths, rows)
                }
                Flow::Columns { min, most } | Flow::Masonry { min, most } => {
                    let n = columns(width, min, most, gap);
                    let each = (width - gap * (n - 1)) / n;
                    let widths = vec![each; children.len()];
                    let rows = (0..children.len())
                        .step_by(n as usize)
                        .map(|i| i..(i + n as usize).min(children.len()))
                        .collect();
                    (widths, rows)
                }
            };
            let mut y = 0;
            for row in rows {
                let h = row
                    .clone()
                    .map(|i| children[i].measure(gtk::Orientation::Vertical, widths[i]).1)
                    .max()
                    .unwrap_or(0);
                let mut x = 0;
                for i in row {
                    put(&children[i], x, y, widths[i], h);
                    x += widths[i] + gap;
                }
                y += h + gap;
            }
            (y - gap).max(0)
        }
    }

    fn children(w: &gtk::Widget) -> Vec<gtk::Widget> {
        let mut out = Vec::new();
        let mut next = w.first_child();
        while let Some(c) = next {
            next = c.next_sibling();
            if c.should_layout() {
                out.push(c);
            }
        }
        out
    }
}

glib::wrapper! {
    pub struct WrapLayout(ObjectSubclass<imp::WrapLayout>) @extends gtk::LayoutManager;
}

/// A box that lays its children out in `flow`.
pub fn wrap_box(flow: Flow, gap: i32) -> gtk::Box {
    let layout: WrapLayout = glib::Object::new();
    layout.imp().flow.set(flow);
    layout.imp().gap.set(gap);
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    b.set_layout_manager(Some(layout));
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaks_lines_like_a_paragraph() {
        assert_eq!(lines(&[50, 50, 50], 110, 10), [0..2, 2..3]);
        assert_eq!(lines(&[200, 50], 110, 10), [0..1, 1..2]);
        assert!(lines(&[], 100, 10).is_empty());
    }

    #[test]
    fn column_count_follows_the_width() {
        assert_eq!(columns(1072, 320, 3, 16), 3);
        assert_eq!(columns(712, 320, 3, 16), 2);
        assert_eq!(columns(300, 320, 3, 16), 1);
        assert_eq!(columns(4000, 320, 3, 16), 3);
    }

    #[test]
    fn masonry_deals_round_robin_and_stacks_each_column() {
        let (places, total) = masonry(&[100, 50, 80, 30, 20, 60], 3, 16);
        assert_eq!(places, [(0, 0), (1, 0), (2, 0), (0, 116), (1, 66), (2, 96)]);
        // Columns end at 146, 86 and 156.
        assert_eq!(total, 156);
        // A taller first card only pushes down its own column.
        let (taller, _) = masonry(&[300, 50, 80, 30, 20, 60], 3, 16);
        assert_eq!(taller[3], (0, 316));
        assert_eq!(taller[4], places[4]);
        assert_eq!(taller[5], places[5]);
    }

    #[test]
    fn masonry_in_one_column_is_a_plain_stack() {
        assert_eq!(masonry(&[10, 20], 1, 8), (vec![(0, 0), (0, 18)], 38));
        assert_eq!(masonry(&[], 3, 8), (vec![], 0));
        assert_eq!(masonry(&[10], 0, 8), (vec![(0, 0)], 10));
    }
}
