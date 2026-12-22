//! Ctrl K: one search across pages, capture actions, tools and clips.
#[cfg(windows)]
use crate::rune_capture::NativeMode;
use crate::features::Feature;
use crate::{
    recordings,
    rune_theme::{self as theme, c, icons},
    rune_ui::{Page, State},
};
use rune::{El, Icon, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use std::path::PathBuf;
use toolkit::utilities::Tool;

pub struct Palette {
    pub query: TextEdit,
    pub selected: usize,
}

#[derive(Clone)]
enum Target {
    Page(Page),
    Trash,
    SaveReplay,
    ToggleReplay,
    ToggleRecord,
    Screenshot(toolkit::core::workflow::CaptureTarget),
    OpenFile,
    Tool(Tool),
    /// A section of the Settings page.
    Settings(usize),
    Ruler,
    PickColor,
    ScrollingCapture,
    Clip(PathBuf),
}

struct Item {
    group: &'static str,
    icon: &'static Icon,
    title: String,
    hint: String,
    /// Other words that find it.
    keywords: &'static str,
    target: Target,
}

/// How well `item` fits the words typed, best first; `None` when a word is nowhere in it.
fn rank(item: &Item, words: &[&str]) -> Option<u8> {
    let title = item.title.to_lowercase();
    let mut worst = 0;
    for word in words {
        let at = if title.starts_with(word) {
            0
        } else if title.split([' ', '-', '_', '.']).any(|part| part.starts_with(word)) {
            1
        } else if title.contains(word) {
            2
        } else if item.keywords.contains(word) || item.group.to_lowercase().contains(word) {
            3
        } else {
            return None;
        };
        worst = worst.max(at);
    }
    Some(worst)
}

pub fn toggle(s: &mut State) {
    s.palette = match s.palette.take() {
        Some(_) => None,
        None => {
            let mut query = TextEdit::new("");
            query.focused = true;
            Some(Palette { query, selected: 0 })
        }
    };
}

fn items(s: &State) -> Vec<Item> {
    use toolkit::core::workflow::CaptureTarget;
    let query = s
        .palette
        .as_ref()
        .map(|p| p.query.text.trim().to_lowercase())
        .unwrap_or_default();
    let keys = &s.preferences.hotkeys;
    let mut all = vec![
        Item {
            group: "Actions",
            icon: &icons::DOWNLOAD,
            title: "Save replay".into(),
            hint: crate::rune_ui::keys(&keys[1]),
            keywords: "",
            target: Target::SaveReplay,
        },
        Item {
            group: "Actions",
            icon: &icons::POWER,
            title: replay_command_title(s).into(),
            hint: crate::rune_ui::keys(&keys[0]),
            keywords: "",
            target: Target::ToggleReplay,
        },
        Item {
            group: "Actions",
            icon: &icons::CAPTURE,
            title: recording_command_title(s).into(),
            hint: crate::rune_ui::keys(&keys[2]),
            keywords: "",
            target: Target::ToggleRecord,
        },
        Item {
            group: "Actions",
            icon: &icons::REGION,
            title: "Screenshot region".into(),
            hint: crate::rune_ui::keys(&keys[3]),
            keywords: "",
            target: Target::Screenshot(CaptureTarget::Region),
        },
        Item {
            group: "Actions",
            icon: &icons::DISPLAY,
            title: "Screenshot screen".into(),
            hint: crate::rune_ui::keys(&keys[4]),
            keywords: "",
            target: Target::Screenshot(CaptureTarget::Fullscreen),
        },
        Item {
            group: "Actions",
            icon: &icons::WINDOW,
            title: "Screenshot window".into(),
            hint: crate::rune_ui::keys(&keys[5]),
            keywords: "",
            target: Target::Screenshot(CaptureTarget::Window),
        },
        Item {
            group: "Actions",
            icon: &icons::REGION,
            title: "Screenshot last region".into(),
            hint: String::new(),
            keywords: "",
            target: Target::Screenshot(CaptureTarget::LastRegion),
        },
        Item {
            group: "Actions",
            icon: &icons::REGION,
            title: "Scrolling capture".into(),
            hint: String::new(),
            keywords: "",
            target: Target::ScrollingCapture,
        },
        Item {
            group: "Actions",
            icon: &icons::RULER,
            title: "Screen ruler".into(),
            hint: String::new(),
            keywords: "",
            target: Target::Ruler,
        },
        Item {
            group: "Actions",
            icon: &icons::PICKER,
            title: "Pick color from screen".into(),
            hint: String::new(),
            keywords: "",
            target: Target::PickColor,
        },
        Item {
            group: "Actions",
            icon: &icons::FILE,
            title: "Open file…".into(),
            hint: "Ctrl O".into(),
            keywords: "",
            target: Target::OpenFile,
        },
    ];
    #[cfg(windows)]
    all.retain(|item| match &item.target {
        Target::SaveReplay => s.capture.can_save_replay(),
        Target::ToggleReplay => s.capture.can_toggle_mode(NativeMode::Replay),
        Target::ToggleRecord => s.capture.can_toggle_mode(NativeMode::Recording),
        _ => true,
    });
    for (page, i, title) in [
        (Page::Library, &icons::LIBRARY, "Library"),
        (Page::Capture, &icons::CAPTURE, "Capture"),
        (Page::Tools, &icons::TOOLS, "Tools"),
        (Page::Disk, &icons::DISK, "Disk usage"),
        (Page::Settings, &icons::SETTINGS, "Settings"),
    ] {
        all.push(Item {
            group: "Go to",
            icon: i,
            title: title.into(),
            hint: String::new(),
            keywords: "",
            target: Target::Page(page),
        });
    }
    all.push(Item {
        group: "Go to",
        icon: &icons::TRASH,
        title: "Trash recovery".into(),
        hint: "Restore removed captures".into(),
        keywords: "deleted undelete restore",
        target: Target::Trash,
    });
    for tool in Tool::ALL {
        all.push(Item {
            group: "Tools",
            icon: crate::rune_tools::tool_icon(tool),
            title: crate::rune_tools::tool_title(tool).into(),
            hint: String::new(),
            keywords: "",
            target: Target::Tool(tool),
        });
    }
    for (i, (title, keywords)) in crate::rune_ui::SECTIONS.into_iter().enumerate() {
        all.push(Item {
            group: "Settings",
            icon: &icons::SETTINGS,
            title: format!("{title} settings"),
            hint: String::new(),
            keywords,
            target: Target::Settings(i),
        });
    }
    let words: Vec<&str> = query.split_whitespace().collect();
    let mut clips = 0;
    for path in &s.files {
        if clips == 8 {
            break;
        }
        let title = crate::rune_ui::clip_title(s, path);
        let lower = title.to_lowercase();
        if !words.iter().all(|word| lower.contains(word)) {
            continue;
        }
        clips += 1;
        all.push(Item {
            group: "Captures",
            icon: if recordings::is_image(path) {
                &icons::IMAGE
            } else {
                &icons::FILM
            },
            title,
            hint: String::new(),
            keywords: "",
            target: Target::Clip(path.clone()),
        });
    }
    all.retain(|item| match &item.target {
        Target::Page(page) => s.page_available(*page),
        Target::SaveReplay | Target::ToggleReplay | Target::ToggleRecord => s.allows(Feature::Recording),
        Target::Screenshot(_) => s.allows(Feature::Screenshots),
        Target::Tool(_) | Target::Ruler | Target::PickColor => s.allows(Feature::Utilities),
        Target::ScrollingCapture => s.allows(Feature::Screenshots),
        Target::OpenFile => s.page_available(Page::Editor),
        Target::Clip(path) => s.allows(if recordings::is_image(path) { Feature::ImageEditing } else { Feature::VideoEditing }),
        Target::Trash | Target::Settings(_) => true,
    });
    if words.is_empty() {
        all.retain(|i| i.group != "Tools" && i.group != "Settings");
        return all;
    }
    // Groups stay together, led by the one with the best match; within one, best first.
    let mut found: Vec<(u8, Item)> =
        all.into_iter().filter_map(|item| Some((rank(&item, &words)?, item))).collect();
    let mut groups: Vec<(u8, &'static str)> = Vec::new();
    for (rank, item) in &found {
        match groups.iter_mut().find(|(_, group)| *group == item.group) {
            Some((best, _)) => *best = (*best).min(*rank),
            None => groups.push((*rank, item.group)),
        }
    }
    groups.sort_by_key(|(best, _)| *best);
    let place = |item: &Item| groups.iter().position(|(_, group)| *group == item.group);
    found.sort_by_key(|(rank, item)| (place(item), *rank));
    found.into_iter().map(|(_, item)| item).collect()
}

fn replay_command_title(_s: &State) -> &'static str {
    #[cfg(windows)]
    if _s.capture.is_active_mode(NativeMode::Replay) {
        return "Turn off instant replay";
    }
    "Turn on instant replay"
}
fn recording_command_title(_s: &State) -> &'static str {
    #[cfg(windows)]
    if _s.capture.is_active_mode(NativeMode::Recording) {
        return "Stop recording";
    }
    "Start recording"
}

fn run(s: &mut State, tx: &mut Tx, target: Target) {
    s.palette = None;
    match target {
        Target::Page(page) => {
            s.close_trash();
            s.go(page);
        }
        Target::Trash => {
            s.go(Page::Library);
            s.load_trash();
            s.trash_open = true;
        }
        Target::Settings(section) => {
            s.close_trash();
            s.go(Page::Settings);
            s.settings_tab = section;
        }
        Target::OpenFile => s.browse(tx),
        Target::Tool(tool) => crate::rune_tools::open_tool(s, tool),
        Target::Ruler => crate::rune_screen_tools::ruler(s),
        Target::PickColor => crate::rune_screen_tools::pick_color(s),
        Target::Clip(path) => s.open(path),
        #[cfg(windows)]
        Target::SaveReplay => s.save_replay(),
        #[cfg(windows)]
        Target::ToggleReplay => s.toggle_capture(NativeMode::Replay),
        #[cfg(windows)]
        Target::ToggleRecord => s.toggle_capture(NativeMode::Recording),
        #[cfg(windows)]
        Target::Screenshot(toolkit::core::workflow::CaptureTarget::Window) => {
            crate::rune_tools::choose_screenshot_window(s)
        }
        #[cfg(windows)]
        Target::Screenshot(target) => crate::rune_tools::screenshot(s, target),
        #[cfg(windows)]
        Target::ScrollingCapture => crate::rune_scrolling::start(s),
        #[cfg(not(windows))]
        Target::ScrollingCapture => {
            s.notice = "Scrolling capture is not supported yet on this platform.".into();
        }
        #[cfg(not(windows))]
        Target::SaveReplay
        | Target::ToggleReplay
        | Target::ToggleRecord
        | Target::Screenshot(_) => s.notice = "Capture is available on Windows.".into(),
    }
}

fn activate(s: &mut State, tx: &mut Tx) {
    let list = items(s);
    let selected = s.palette.as_ref().map_or(0, |p| p.selected.min(list.len().saturating_sub(1)));
    if let Some(item) = list.into_iter().nth(selected) {
        run(s, tx, item.target);
    }
}

fn step(s: &mut State, tx: &mut Tx, by: isize) {
    let count = items(s).len();
    if let Some(p) = &mut s.palette
        && count > 0
    {
        p.selected = (p.selected as isize + by).rem_euclid(count as isize) as usize;
        tx.scroll_into_view(format!("palette-{}", p.selected));
    }
}

/// Keys while the palette is open but its field isn't focused.
pub fn key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Escape => s.palette = None,
        Key::Up => step(s, tx, -1),
        Key::Down => step(s, tx, 1),
        Key::Enter => activate(s, tx),
        _ => return false,
    }
    true
}

pub fn view(s: &State) -> Option<El> {
    let p = s.palette.as_ref()?;
    let list = items(s);
    let empty = list.is_empty();
    let selected = p.selected.min(list.len().saturating_sub(1));
    let query = theme::input(
        "palette-query",
        "Search captures, tools, actions and settings",
        &p.query,
        |s| &mut s.palette.as_mut().expect("palette open").query,
    )
    .on_input_change(|s: &mut State, _| {
        if let Some(p) = &mut s.palette {
            p.selected = 0;
        }
    })
    .on_input_key(|s: &mut State, event, tx| match event.key {
        Key::Up => {
            step(s, tx, -1);
            true
        }
        Key::Down => {
            step(s, tx, 1);
            true
        }
        Key::Escape => {
            s.palette = None;
            true
        }
        _ => false,
    })
    .on_submit(|s: &mut State, tx| activate(s, tx));
    let search = theme::field_shell(
        Some(theme::glyph(&icons::SEARCH, 16.0, c(theme::T3))),
        query,
    )
    .h(44.0);
    let mut results = col().w_full().gap(1.0).padding(6.0);
    let mut group = "";
    for (i, item) in list.into_iter().enumerate() {
        if item.group != group {
            group = item.group;
            results = results.child(
                theme::section_label(group)
                    .px(10.0)
                    .pt(if i == 0 { 4.0 } else { 10.0 })
                    .pb(4.0),
            );
        }
        let on = i == selected;
        let target = item.target.clone();
        let mut line = row()
            .key(format!("palette-{i}"))
            .role("option")
            .label(item.title.clone())
            .checked(on)
            .focusable(true)
            .h(36.0)
            .px(10.0)
            .gap(10.0)
            .center_y()
            .radius(6.0)
            .hover(theme::white(0.05))
            .on_press_tx(move |s: &mut State, tx| run(s, tx, target.clone()))
            .child(theme::glyph(
                item.icon,
                16.0,
                c(if on { theme::T1 } else { theme::T3 }),
            ))
            .child(
                text(item.title)
                    .font(theme::BODY)
                    .color(c(theme::T1))
                    .single_line()
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        if !item.hint.is_empty() {
            line = line.child(theme::kbd(item.hint));
        }
        if on {
            line = line.fill(theme::white(0.08));
        }
        results = results.child(line);
    }
    if empty {
        results = results.child(theme::small("Nothing matches. Try fewer words.").px(10.0).py(8.0).role("status"));
    }
    let panel = theme::floating(
        col()
            .key("palette")
            .role("dialog")
            .label("Search")
            .w(600.0)
            .modal(true, |s: &mut State| s.palette = None),
    )
    .child(row().padding(8.0).child(search.grow(1.0)))
    .child(theme::hr())
    .child(
        results
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .max_h(456.0),
    );
    Some(
        el().key("palette-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(theme::black(0.45))
            .on_press(|s: &mut State| s.palette = None)
            .child(
                row()
                    .w_full()
                    .pt(72.0)
                    .justify_center()
                    .items_start()
                    .child(panel.on_press(|_: &mut State| {})),
            ),
    )
}

#[cfg(test)]
mod feature_tests {
    use super::*;
    #[test]
    fn palette_follows_features_and_keeps_imported_video_without_recording() {
        let mut state = State::with_headless(true);
        state.preferences.features.set(Feature::Recording, false);
        state.preferences.features.set(Feature::Screencasts, false);
        state.files.push(PathBuf::from("shadowplay.mp4"));
        let available = items(&state);
        assert!(available.iter().any(|i| matches!(i.target, Target::Clip(_))));
        assert!(available.iter().any(|i| matches!(i.target, Target::Screenshot(_))));
        assert!(!available.iter().any(|i| matches!(i.target, Target::SaveReplay | Target::ToggleReplay | Target::ToggleRecord)));
        state.preferences.features.set(Feature::VideoEditing, false);
        assert!(!items(&state).iter().any(|i| matches!(i.target, Target::Clip(_))));
        for f in Feature::ALL { state.preferences.features.set(f, false); }
        assert!(items(&state).iter().all(|i| matches!(i.target,
            Target::Page(Page::Library | Page::Settings) | Target::Trash)));
    }
    fn titles(state: &mut State, query: &str) -> Vec<String> {
        state.palette = Some(Palette { query: TextEdit::new(query), selected: 0 });
        items(state).into_iter().map(|i| i.title).collect()
    }
    #[test]
    fn settings_are_found_by_what_they_contain() {
        let mut state = State::with_headless(true);
        for (query, section) in [
            ("proxy", "App settings"),
            ("hotkeys", "Shortcuts settings"),
            ("immich", "Uploads settings"),
            ("ffmpeg", "Diagnostics settings"),
            ("audio settings", "Audio settings"),
        ] {
            assert_eq!(titles(&mut state, query).first().map(String::as_str), Some(section), "{query}");
        }
        assert!(!titles(&mut state, "").iter().any(|t| t.ends_with(" settings")), "only when searched for");
    }
    #[test]
    fn the_panel_is_as_tall_as_its_results() {
        let mut state = State::with_headless(true);
        toggle(&mut state);
        let env = rune::Env::new(true, 1.0);
        let mut rt = rune::Runtime::new(state, crate::rune_ui::view, (1200.0, 800.0), env);
        let mut height = |query: &str| {
            rt.state.palette.as_mut().unwrap().query = TextEdit::new(query);
            rt.invalidate();
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
            assert!(rt.find("palette-0").is_some(), "{query:?} shows its results");
            let elements = rt.elements();
            elements.iter().find(|e| e.key.as_deref() == Some("palette")).unwrap().rect[3]
        };
        let (all, one) = (height(""), height("proxy"));
        assert!(all > 400.0 && all < 540.0, "a long list scrolls: {all}");
        assert!(one > 90.0 && one < 160.0, "a short one leaves no empty space: {one}");
    }
    #[test]
    fn words_match_in_any_order_and_better_matches_come_first() {
        let mut state = State::with_headless(true);
        state.files = ["Region report.png", "holiday.mp4"].map(PathBuf::from).to_vec();
        let found = titles(&mut state, "region screenshot");
        assert_eq!(found, ["Screenshot region", "Screenshot last region"]);
        assert_eq!(titles(&mut state, "holi"), ["holiday.mp4"]);
        assert_eq!(titles(&mut state, "sett")[0], "Settings");
        assert!(titles(&mut state, "no such thing").is_empty());
    }
}
