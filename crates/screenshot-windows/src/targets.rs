//! Snap targets for the region overlay: each top-level window's frame, its client area and
//! its child controls, ordered so that "the first rectangle containing the pointer" is the
//! deepest target under it.
//!
//! The overlay hit-tests its window list front to back and takes the first match. Listing
//! every window's subtree *innermost first* (post-order: a control's own children before
//! the control, the controls before the client area, the client area before the frame), and
//! the windows themselves front to back, makes that rule snap to the deepest control while
//! a window in front still hides everything behind it: every child rectangle is clipped to
//! its parent's (child windows are clipped to the parent's client area by default), so a
//! back window's entries can only match where its own frame is not covered by an earlier
//! window's entries.
//!
//! This module is platform independent; `windows.rs` gathers the raw handles and
//! rectangles.

use image_types::{Rect, WindowInfo};

use crate::filter::format_window_id;

/// Most child controls listed across all windows. Huge trees (IDEs, browsers with
/// accessibility windows) would otherwise slow enumeration and every pointer move.
pub(crate) const MAX_CHILD_TARGETS: usize = 2_000;

/// Deepest child nesting followed; deeper controls are dropped.
const MAX_DEPTH: usize = 32;

/// A visible child window as reported by `EnumChildWindows` (which walks each parent's
/// children in z-order, top first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChildWindow {
    pub(crate) handle: isize,
    pub(crate) parent: isize,
    /// Window rectangle in physical desktop pixels.
    pub(crate) rect: Rect,
}

/// One top-level window with its client area and child controls.
#[derive(Debug, Clone)]
pub(crate) struct WindowTree {
    pub(crate) handle: isize,
    pub(crate) info: WindowInfo,
    /// Client area in desktop pixels, if it could be queried.
    pub(crate) client: Option<Rect>,
    pub(crate) children: Vec<ChildWindow>,
}

/// Flattens windows (front to back) into the overlay's innermost-first target list. Child
/// targets carry their top-level window's title and app name (so `%t` file names still
/// work) and their own window id.
pub(crate) fn flatten(trees: &[WindowTree]) -> Vec<WindowInfo> {
    let mut out = Vec::new();
    for tree in trees {
        let frame = tree.info.rect;
        if tree.info.minimized {
            out.push(tree.info.clone());
            continue;
        }
        let client = tree.client.and_then(|c| c.intersect(frame)).filter(|c| !c.is_empty());
        let clip = client.unwrap_or(frame);
        let target = |handle: isize, rect: Rect| WindowInfo {
            id: format_window_id(handle),
            rect,
            focused: false,
            ..tree.info.clone()
        };
        let mut ctx = Walk { children: &tree.children, out: &mut out, target: &target };
        ctx.subtree(tree.handle, clip, 0);
        if let Some(c) = client.filter(|c| *c != frame) {
            out.push(WindowInfo { rect: c, ..tree.info.clone() });
        }
        out.push(tree.info.clone());
    }
    out
}

struct Walk<'a, F> {
    children: &'a [ChildWindow],
    out: &'a mut Vec<WindowInfo>,
    target: &'a F,
}

impl<F: Fn(isize, Rect) -> WindowInfo> Walk<'_, F> {
    /// Emits the children of `parent` (front first), each after its own subtree.
    fn subtree(&mut self, parent: isize, clip: Rect, depth: usize) {
        if depth >= MAX_DEPTH {
            return;
        }
        for child in self.children.iter().filter(|c| c.parent == parent && c.handle != parent) {
            let Some(rect) = child.rect.intersect(clip).filter(|r| !r.is_empty()) else {
                continue;
            };
            self.subtree(child.handle, rect, depth + 1);
            // A control exactly covering its parent adds nothing to snap to.
            if rect != clip {
                self.out.push((self.target)(child.handle, rect));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str, rect: Rect) -> WindowInfo {
        WindowInfo {
            id: id.into(),
            title: format!("{id} title"),
            app_name: Some("app.exe".into()),
            rect,
            minimized: false,
            focused: true,
        }
    }

    fn child(handle: isize, parent: isize, rect: Rect) -> ChildWindow {
        ChildWindow { handle, parent, rect }
    }

    fn ids(list: &[WindowInfo]) -> Vec<&str> {
        list.iter().map(|w| w.id.as_str()).collect()
    }

    #[test]
    fn subtrees_are_innermost_first_and_windows_front_to_back() {
        let front = WindowTree {
            handle: 1,
            info: info("1", Rect::new(500, 0, 200, 200)),
            client: Some(Rect::new(505, 30, 190, 165)),
            children: vec![child(11, 1, Rect::new(510, 40, 50, 20))],
        };
        let back = WindowTree {
            handle: 2,
            info: info("2", Rect::new(0, 0, 800, 600)),
            client: Some(Rect::new(8, 31, 784, 561)),
            children: vec![
                // EnumChildWindows order: a parent precedes its descendants.
                child(21, 2, Rect::new(8, 31, 784, 40)),  // toolbar
                child(211, 21, Rect::new(10, 35, 30, 30)), // button on the toolbar
                child(212, 21, Rect::new(780, 35, 40, 30)), // button partly outside: clipped
                child(22, 2, Rect::new(8, 71, 784, 521)), // document view
                child(23, 2, Rect::new(0, 0, 0, 0)),     // empty: dropped
            ],
        };
        let list = flatten(&[front, back]);
        assert_eq!(
            ids(&list),
            vec!["11", "1", "1", "211", "212", "21", "22", "2", "2"],
            "front window's subtree, then the back window's, each deepest first"
        );
        assert_eq!(list[1].rect, Rect::new(505, 30, 190, 165), "client area before the frame");
        assert_eq!(list[2].rect, Rect::new(500, 0, 200, 200));
        assert_eq!(list[4].rect, Rect::new(780, 35, 12, 30), "clipped to the toolbar");
        assert_eq!(list[3].title, "2 title", "controls carry the window's title");
        assert_eq!(list[3].app_name.as_deref(), Some("app.exe"));
        assert!(!list[3].focused);
        assert!(list[8].focused, "the frame keeps its own flags");
    }

    #[test]
    fn same_size_client_and_full_cover_children_add_no_duplicates() {
        let tree = WindowTree {
            handle: 1,
            info: info("1", Rect::new(0, 0, 100, 100)),
            client: Some(Rect::new(0, 0, 100, 100)),
            children: vec![
                child(2, 1, Rect::new(0, 0, 100, 100)),
                child(3, 2, Rect::new(10, 10, 20, 20)),
            ],
        };
        let list = flatten(&[tree]);
        assert_eq!(ids(&list), vec!["3", "1"], "the full-cover panel is skipped, its child kept");
    }

    #[test]
    fn minimized_windows_and_children_outside_the_client_area() {
        let minimized = WindowTree {
            handle: 1,
            info: WindowInfo { minimized: true, ..info("1", Rect::new(0, 0, 100, 100)) },
            client: None,
            children: vec![child(2, 1, Rect::new(10, 10, 20, 20))],
        };
        let outside = WindowTree {
            handle: 3,
            info: info("3", Rect::new(0, 0, 100, 100)),
            client: Some(Rect::new(0, 20, 100, 80)),
            children: vec![child(4, 3, Rect::new(10, 0, 20, 20))], // entirely in the caption
        };
        assert_eq!(ids(&flatten(&[minimized, outside])), vec!["1", "3", "3"]);
    }

    #[test]
    fn self_parented_or_cyclic_input_terminates() {
        let tree = WindowTree {
            handle: 1,
            info: info("1", Rect::new(0, 0, 100, 100)),
            client: None,
            children: vec![
                child(5, 5, Rect::new(10, 10, 20, 20)),
                child(6, 7, Rect::new(10, 10, 21, 20)),
                child(7, 6, Rect::new(10, 10, 22, 20)),
            ],
        };
        assert_eq!(ids(&flatten(&[tree])), vec!["1"]);
    }
}
