//! The Library page: the capture grid, what can be done with a capture, and Trash recovery.
use super::*;
use crate::{preferences::LibrarySort, recordings::LocalTime, rune_uploads::Card};
use rune::{PopupAnchor, PopupItem, PopupMenu, TextStyle};
use std::{cell::Ref, path::Path, rc::Rc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LibraryFilter {
    All,
    Kind(recordings::CaptureKind),
    Favorites,
}

const FILTERS: [(LibraryFilter, &str); 5] = [
    (LibraryFilter::All, "All"),
    (LibraryFilter::Kind(recordings::CaptureKind::Replay), "Replays"),
    (LibraryFilter::Kind(recordings::CaptureKind::Recording), "Recordings"),
    (LibraryFilter::Kind(recordings::CaptureKind::Screenshot), "Screenshots"),
    (LibraryFilter::Favorites, "Favorites"),
];

fn shown(s: &State, path: &Path) -> bool {
    match s.filter {
        LibraryFilter::Kind(kind) => recordings::capture_kind(path) == Some(kind),
        LibraryFilter::Favorites => s.preferences.favorites.contains(path),
        LibraryFilter::All => true,
    }
}

pub(super) const LIBRARY_PAGE_SIZE: usize = 100;
pub(super) struct LibraryResults {
    query: String,
    filter: LibraryFilter,
    sort: LibrarySort,
    indices: Vec<usize>,
}

pub(super) fn scan_library(s: &State, query: &str) -> Vec<usize> {
    let mut indices: Vec<usize> = s
        .files
        .iter()
        .enumerate()
        .filter(|(_, path)| {
            shown(s, path)
                && (query.is_empty()
                    || clip_title(s, path).to_lowercase().contains(query)
                    || path.to_string_lossy().to_lowercase().contains(query))
        })
        .map(|(i, _)| i)
        .collect();
    match s.preferences.library_sort {
        // The order the scanner lists files in.
        LibrarySort::Newest => {}
        LibrarySort::Oldest => indices.reverse(),
        LibrarySort::Name => {
            indices.sort_by_cached_key(|&i| clip_title(s, &s.files[i]).to_lowercase())
        }
    }
    indices
}

pub(super) fn library_matches(s: &State) -> Ref<'_, [usize]> {
    let query = s.search.text.to_lowercase();
    let sort = s.preferences.library_sort;
    let cached = s
        .library_results
        .borrow()
        .as_ref()
        .is_some_and(|r| r.query == query && r.filter == s.filter && r.sort == sort);
    if !cached {
        let indices = scan_library(s, &query);
        *s.library_results.borrow_mut() =
            Some(LibraryResults { query, filter: s.filter, sort, indices });
    }
    Ref::map(s.library_results.borrow(), |r| r.as_ref().unwrap().indices.as_slice())
}

pub(super) fn library_offset(s: &State, total: usize) -> usize {
    s.library_page.min(total.saturating_sub(1) / LIBRARY_PAGE_SIZE) * LIBRARY_PAGE_SIZE
}

pub(super) fn visible_thumbnail_paths(s: &State) -> Vec<PathBuf> {
    if s.page != Page::Library || s.trash_open {
        return Vec::new();
    }
    let matches = library_matches(s);
    let offset = library_offset(s, matches.len());
    matches.iter().skip(offset).take(LIBRARY_PAGE_SIZE).map(|&i| s.files[i].clone()).collect()
}

/// The heading a capture is listed under.
fn group_name(when: Option<LocalTime>, now: Option<LocalTime>) -> String {
    let (Some(t), Some(now)) = (when, now) else {
        return "Unknown date".into();
    };
    match now.day_number() - t.day_number() {
        ..=0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => "Last 7 days".into(),
        _ if t.year == now.year => t.month_long().into(),
        _ => format!("{} {}", t.month_long(), t.year),
    }
}

/// When a capture was made, as precisely as its heading leaves open.
fn stamp(when: Option<LocalTime>, now: Option<LocalTime>) -> String {
    let (Some(t), Some(now)) = (when, now) else {
        return String::new();
    };
    match now.day_number() - t.day_number() {
        ..=1 => format!("{:02}:{:02}", t.hour, t.minute),
        _ if t.year == now.year => {
            format!("{} {} {:02}:{:02}", t.day, t.month_name(), t.hour, t.minute)
        }
        _ => format!("{} {} {}", t.day, t.month_name(), t.year),
    }
}

/// Narrowest a card gets before the grid drops a column, and the space between cards.
const CARD_W: f32 = 264.0;
const CARD_GAP: f32 = 16.0;

/// How many cards fit beside the rail in a window this wide.
fn columns(window: f32) -> usize {
    let width = window - RAIL_W - 2.0 * PAGE_X;
    (((width + CARD_GAP) / (CARD_W + CARD_GAP)).floor() as usize).max(1)
}

/// The card an arrow, Home or End moves to from card `at`, by the rows on screen.
fn neighbour(rows: &[Vec<usize>], at: usize, key: &Key) -> Option<usize> {
    let row = rows.iter().position(|cards| cards.contains(&at))?;
    let column = rows[row].iter().position(|&card| card == at)?;
    let beside = |row: Option<usize>| {
        let cards = rows.get(row?)?;
        cards.get(column.min(cards.len().checked_sub(1)?)).copied()
    };
    let order = || rows.iter().flatten().copied();
    match key {
        Key::Left => order().take_while(|&card| card != at).last(),
        Key::Right => order().skip_while(|&card| card != at).nth(1),
        Key::Up => beside(row.checked_sub(1)),
        Key::Down => beside(Some(row + 1)),
        Key::Home => order().next(),
        Key::End => order().last(),
        _ => None,
    }
}

/// Everything a capture's hover buttons, menu and keys can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Open,
    OpenElsewhere,
    CopyFile,
    CopyPath,
    Reveal,
    Upload,
    CopyLink,
    Rename,
    Favorite,
    Remove,
}
impl Action {
    const ALL: [Self; 10] = [
        Self::Open,
        Self::OpenElsewhere,
        Self::CopyFile,
        Self::CopyPath,
        Self::Reveal,
        Self::Upload,
        Self::CopyLink,
        Self::Rename,
        Self::Favorite,
        Self::Remove,
    ];
    fn id(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::OpenElsewhere => "open-elsewhere",
            Self::CopyFile => "copy-file",
            Self::CopyPath => "copy-path",
            Self::Reveal => "reveal",
            Self::Upload => "upload",
            Self::CopyLink => "copy-link",
            Self::Rename => "rename",
            Self::Favorite => "favorite",
            Self::Remove => "remove",
        }
    }
}

/// Imported files stay where they are: removing one only forgets it.
fn is_reference(s: &State, path: &Path) -> bool {
    !crate::preferences::lookup_key(path)
        .starts_with(crate::preferences::lookup_key(&s.preferences.folder))
}

fn menu(s: &State, path: &Path) -> PopupMenu {
    let item = |action: Action, title: &str, keys: &str| {
        let item = PopupItem::new(action.id(), title);
        match keys.parse() {
            Ok(shortcut) => item.key_equivalent(shortcut),
            Err(_) => item,
        }
    };
    let editor = if recordings::is_image(path) { Feature::ImageEditing } else { Feature::VideoEditing };
    let mut menu = PopupMenu::new()
        .item(item(Action::Open, "Open in editor", "").enabled(s.allows(editor)))
        .item(item(Action::OpenElsewhere, "Open in default app", ""))
        .separator()
        .item(item(Action::CopyFile, "Copy file", "mod+c"))
        .item(item(Action::CopyPath, "Copy path", ""))
        .item(item(Action::Reveal, "Show in folder", ""));
    if crate::rune_uploads::State::accepts(&s.preferences, path) {
        let (action, title) = match s.uploads.card(path, s.file_times.get(path).copied()) {
            Card::NotUploaded => (Action::Upload, "Upload"),
            Card::Queued | Card::Uploading(_) => (Action::Upload, "Cancel upload"),
            Card::Failed(_) => (Action::Upload, "Retry upload"),
            Card::Uploaded => (Action::CopyLink, "Copy link"),
        };
        menu = menu.separator().item(item(action, title, ""));
    }
    let starred = s.preferences.favorites.contains(path);
    menu.separator()
        .item(item(Action::Rename, "Rename…", "f2"))
        .item(item(Action::Favorite, "Favorite", "").checked(starred))
        .separator()
        .item(item(
            Action::Remove,
            if is_reference(s, path) { "Remove from Library" } else { "Move to Trash" },
            "delete",
        ))
}

fn open_menu(s: &State, tx: &mut Tx, path: &Path, at: impl Into<PopupAnchor>) {
    let target = path.to_path_buf();
    tx.popup_menu(menu(s, path), at, move |s: &mut State, picked, tx| {
        if let Some(action) = Action::ALL.into_iter().find(|a| Some(a.id()) == picked) {
            run(s, tx, &target, action);
        }
    });
}

pub(super) fn run(s: &mut State, tx: &mut Tx, path: &Path, action: Action) {
    let path = path.to_path_buf();
    match action {
        Action::Open => s.open(path),
        Action::OpenElsewhere => {
            if let Err(error) = tx.open_path(&path) {
                s.notify(NoticeKind::Error, format!("Could not open the capture: {error}"));
            }
        }
        Action::CopyFile => s.job(move || {
            use toolkit::core::workflow::Clipboard;
            toolkit::services::SystemClipboard::new(Default::default())
                .set_files(&[path])
                .map(|()| JobResult::Notice("File copied. Paste it into a chat, an email or a folder.".into()))
                .map_err(|error| format!("Could not copy the file: {error}"))
        }),
        Action::CopyPath => {
            tx.copy(recordings::plain_path(&path));
            s.notify(NoticeKind::Success, "Path copied.");
        }
        Action::Reveal => {
            if let Err(error) = tx.reveal_path(&path) {
                s.notify(NoticeKind::Error, format!("Could not show the capture: {error}"));
            }
        }
        Action::Upload => match s.uploads.card(&path, s.file_times.get(&path).copied()) {
            Card::Queued | Card::Uploading(_) => s.uploads.cancel(&s.preferences, path),
            _ => s.uploads.upload(&s.preferences, path),
        },
        Action::CopyLink => s.uploads.copy_link(&s.preferences, path),
        Action::Rename => {
            s.rename_text = TextEdit::new(&clip_title(s, &path));
            s.rename_path = Some(path);
            s.rename_error = None;
            tx.focus("clip-name", true);
        }
        Action::Favorite => {
            if !s.preferences.favorites.remove(&path) {
                s.preferences.favorites.insert(path);
            }
            s.save_preferences();
        }
        Action::Remove => remove(s, path),
    }
}

fn remove(s: &mut State, path: PathBuf) {
    if is_reference(s, &path) {
        let identity = crate::preferences::lookup_key(&path);
        s.preferences
            .imported_files
            .retain(|imported| crate::preferences::lookup_key(imported) != identity);
        if s.save_preferences() {
            s.files.retain(|file| file != &path);
            s.file_times.remove(&path);
            s.library_results.get_mut().take();
            s.notify(
                NoticeKind::Success,
                "Removed from Library. The file is still in its original location.",
            );
            s.refresh();
        }
        return;
    }
    // Close/checkpoint the selected document before moving its recovery.
    if s.editor.path.as_ref() == Some(&path) && !s.editor.close() {
        s.page = Page::Editor;
        return;
    }
    let root = s.preferences.folder.clone();
    s.job(move || {
        recordings::trash(&[path], &root).map(JobResult::Trash).map_err(|e| format!("{e:#}"))
    });
}

/// Adds dropped files to the Library where they are; nothing is copied or moved.
pub(super) fn import(s: &mut State, files: &[PathBuf]) {
    let mut added = 0;
    let mut full = false;
    for path in files.iter().filter(|path| recordings::is_supported(path)) {
        // Files in the capture folder are listed already.
        if !is_reference(s, path) || s.preferences.imported_files.contains(path) {
            continue;
        }
        if s.preferences.imported_files.len() >= crate::preferences::MAX_IMPORTED_FILES {
            full = true;
            break;
        }
        s.preferences.imported_files.insert(path.clone());
        added += 1;
    }
    if added > 0 {
        if !s.save_preferences() {
            return;
        }
        s.refresh();
    }
    if full {
        s.notify(
            NoticeKind::Error,
            format!(
                "Added {added} of {} files. The import limit is {} files.",
                files.len(),
                crate::preferences::MAX_IMPORTED_FILES,
            ),
        );
    } else {
        s.notify(
            NoticeKind::Success,
            match added {
                0 => "Already in your Library.".into(),
                1 => "Added 1 file to your Library.".into(),
                n => format!("Added {n} files to your Library."),
            },
        );
    }
}

pub(super) fn view(s: &State, window: f32) -> El {
    if s.trash_open {
        return trash_view(s);
    }
    let matches = library_matches(s);
    let total = matches.len();
    let offset = library_offset(s, total);
    let now = recordings::local_time(SystemTime::now());
    let when = |i: usize| s.file_times.get(&s.files[i]).and_then(|t| recordings::local_time(*t));

    // Headings only make sense while the grid is in date order.
    let dated = s.preferences.library_sort != LibrarySort::Name;
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for &i in matches.iter().skip(offset).take(LIBRARY_PAGE_SIZE) {
        let name = if dated { group_name(when(i), now) } else { String::new() };
        match groups.last_mut() {
            Some((last, cards)) if *last == name => cards.push(i),
            _ => groups.push((name, vec![i])),
        }
    }
    let columns = columns(window);
    let rows: Rc<Vec<Vec<usize>>> = Rc::new(
        groups.iter().flat_map(|(_, cards)| cards.chunks(columns).map(<[usize]>::to_vec)).collect(),
    );
    let mut body = col().key("library-grid").w_full().gap(18.0).pb(8.0);
    for (name, cards) in &groups {
        if !name.is_empty() {
            body = body.child(
                text(name.clone())
                    .font(GROUP)
                    .color(theme::c(theme::T2))
                    .role("heading")
                    .level(2)
                    .mt(6.0),
            );
        }
        let mut grid = col().w_full().gap(24.0);
        for line in cards.chunks(columns) {
            let mut row = row().w_full().gap(CARD_GAP).items_start();
            for slot in 0..columns {
                row = row.child(match line.get(slot) {
                    Some(&i) => clip_card(s, i, stamp(when(i), now), &rows),
                    None => el().grow(1.0).min_w(0.0),
                });
            }
            grid = grid.child(row);
        }
        body = body.child(grid);
    }
    let pending = s.scanner.as_ref().is_some_and(LibraryScanner::is_pending);
    if total == 0 && !pending && s.library_scan_error.is_none() {
        body = body.child(empty_library(s));
    }
    let extensions = [recordings::IMAGE_EXTENSIONS, recordings::VIDEO_EXTENSIONS].concat();
    let mut page = page()
        .key("library-drop")
        .on_drop_files(|s: &mut State, files, _| import(s, files))
        .accepts_extensions(&extensions)
        .on_drop_hover(|s: &mut State, over, _| s.library_drop = over)
        .on_drop_rejected(|s: &mut State, _, _| {
            s.notify(NoticeKind::Error, "Only images and videos can be added to the Library.")
        })
        .child(toolbar(s, total, pending))
        .children(s.library_scan_error.as_ref().map(|error| {
            theme::small(error.clone()).wrap().role("alert").color(theme::c(theme::REC_T))
        }))
        .child(scroll(body));
    if total > LIBRARY_PAGE_SIZE {
        page = page.child(pager(
            "library",
            offset,
            LIBRARY_PAGE_SIZE,
            total,
            |s, page| s.library_page = page,
        ));
    }
    if s.library_drop {
        page = page.child(
            col()
                .pin(Some(12.0), Some(12.0), Some(12.0), Some(12.0))
                .radius(10.0)
                .fill(theme::c(theme::BG).alpha(0.88))
                .border(2.0, theme::c(theme::ACCENT))
                .center()
                .gap(8.0)
                .child(theme::glyph(&icons::DOWNLOAD, 28.0, theme::c(theme::ACCENT)))
                .child(theme::h2("Drop to add to your Library"))
                .child(theme::small("Files stay where they are.")),
        );
    }
    page
}

fn toolbar(s: &State, total: usize, pending: bool) -> El {
    let all = s.files.len();
    let count = match (pending, total == all) {
        (true, _) if all == 0 => "Scanning…".into(),
        (true, _) => "Refreshing…".into(),
        _ if all == 0 => String::new(),
        (_, true) => format!("{all} {}", if all == 1 { "capture" } else { "captures" }),
        (_, false) => format!("{total} of {all}"),
    };
    let sorts = LibrarySort::ALL;
    let heading = row()
        .w_full()
        .gap(4.0)
        .center_y()
        .child(theme::h1("Library"))
        // A fixed place for the count and scan state, so a scan never moves the grid.
        .child(theme::small(count).role("status").single_line().ml(6.0))
        .child(theme::spacer())
        .child(
            Btn::icon_only(
                "refresh",
                if pending { "Cancel scan" } else { "Refresh" },
                if pending { &icons::CLOSE } else { &icons::RESCAN },
            )
            .on(move |s, _| {
                if pending {
                    s.scanner = None;
                    s.library_scan_error = Some("Library scan cancelled. Refresh when your capture folder is available.".into());
                } else {
                    s.thumbs.invalidate(|_| true);
                    s.refresh();
                }
            })
            .build(),
        )
        .child(
            Btn::icon_only("library-folder", "Open capture folder", &icons::FOLDER)
                .on(|s, tx| {
                    if let Err(error) = tx.open_path(&s.preferences.folder) {
                        s.notify(NoticeKind::Error, format!("Could not open the capture folder: {error}"));
                    }
                })
                .build(),
        )
        .child(
            Btn::icon_only("library-trash", "Trash", &icons::TRASH)
                .on(|s, _| {
                    s.load_trash();
                    s.trash_open = true;
                })
                .build(),
        )
        .child(
            Btn::new("import", "Import")
                .hint("Ctrl O")
                .disabled(!s.page_available(Page::Editor))
                .on(|s, tx| s.browse(tx))
                .build()
                .ml(4.0),
        );
    let narrow = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(theme::chips(
            "library-filter",
            &FILTERS.map(|(_, label)| label),
            FILTERS.iter().position(|(filter, _)| *filter == s.filter).unwrap_or_default(),
            |s, i| {
                if let Some((filter, _)) = FILTERS.get(i) {
                    s.filter = *filter;
                    s.library_page = 0;
                }
            },
        ))
        .child(theme::spacer())
        // One unit, so a narrow window wraps both rather than the last button alone.
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    theme::field_shell(
                        Some(theme::glyph(&icons::SEARCH, 14.0, theme::c(theme::T3))),
                        theme::input("library-search", "Search captures", &s.search, |s| &mut s.search)
                            .on_input_change(|s: &mut State, _| s.library_page = 0),
                    )
                    .w(220.0),
                )
                .child(theme::picker(
                    "library-sort",
                    "Sort by",
                    sorts.map(|sort| sort.label().to_string()).to_vec(),
                    sorts.iter().position(|sort| *sort == s.preferences.library_sort),
                    |s, i| {
                        if let Some(sort) = LibrarySort::ALL.get(i) {
                            s.preferences.library_sort = *sort;
                            s.library_page = 0;
                            s.save_preferences();
                        }
                    },
                )),
        );
    col().w_full().gap(12.0).child(heading).child(narrow)
}

/// Where a long list is, and the way through it. Shown only when there is more than one page.
fn pager(
    key: &str,
    offset: usize,
    size: usize,
    total: usize,
    go: impl Fn(&mut State, usize) + Clone + 'static,
) -> El {
    let page = offset / size;
    let end = (offset + size).min(total);
    let (back, on) = (go.clone(), go);
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .justify_center()
        .child(
            Btn::new(format!("{key}-previous"), "Previous")
                .disabled(offset == 0)
                .on(move |s, _| back(s, page.saturating_sub(1)))
                .build(),
        )
        .child(theme::small(format!("{}–{end} of {total}", offset + 1)).px(8.0))
        .child(
            Btn::new(format!("{key}-next"), "Next")
                .disabled(end >= total)
                .on(move |s, _| on(s, page + 1))
                .build(),
        )
}

const GROUP: TextStyle = TextStyle::new(12.0, 600.0).lh(16.0);
const TITLE: TextStyle = TextStyle::new(13.5, 500.0).lh(20.0);
const STAMP: TextStyle = TextStyle::new(12.0, 440.0).lh(16.0).features("'tnum' 1");

fn empty_library(s: &State) -> El {
    let state = col().w_full().py(72.0).gap(8.0).items_center();
    if !s.files.is_empty() {
        return state
            .child(theme::glyph(&icons::SEARCH, 28.0, theme::c(theme::T3)))
            .child(theme::h2("Nothing matches"))
            .child(theme::small("No capture fits this search and filter."))
            .child(
                Btn::new("library-clear", "Show all captures")
                    .on(|s, _| {
                        s.search = TextEdit::new("");
                        s.filter = LibraryFilter::All;
                        s.library_page = 0;
                    })
                    .build()
                    .mt(8.0),
            );
    }
    // The fastest way to a first capture, for whichever tools are on.
    let start = [
        (Feature::Screenshots, 3, "capture a region"),
        (Feature::Screencasts, 6, "record your screen"),
        (Feature::Recording, 2, "start recording"),
    ]
    .into_iter()
    .find(|(feature, i, _)| s.allows(*feature) && !s.preferences.hotkeys[*i].is_empty())
    .map(|(_, i, what)| format!("Press {} to {what}, or drop files here.", keys(&s.preferences.hotkeys[i])))
    .unwrap_or_else(|| "Drop images and videos here to add them.".into());
    state
        .child(theme::glyph(&icons::LIBRARY, 28.0, theme::c(theme::T3)))
        .child(theme::h2("No captures yet"))
        .child(theme::small(start))
        .child(
            row()
                .gap(8.0)
                .mt(8.0)
                .children(s.page_available(Page::Capture).then(|| {
                    Btn::new("library-capture", "Go to Capture")
                        .primary()
                        .on(|s, _| s.go(Page::Capture))
                        .build()
                }))
                .children(s.page_available(Page::Editor).then(|| {
                    Btn::new("library-import", "Import a file…").on(|s, tx| s.browse(tx)).build()
                })),
        )
}

fn clip_card(s: &State, i: usize, stamp: String, rows: &Rc<Vec<Vec<usize>>>) -> El {
    let path = &s.files[i];
    let name = clip_title(s, path);
    // The stamp beside it already gives the time a generated name repeats.
    let title = match recordings::generated(path) {
        Some((kind, _)) if s.preferences.custom_display_name(path).is_none() => kind.to_string(),
        _ => name.clone(),
    };
    let act = |action: Action| {
        let path = path.clone();
        move |s: &mut State, tx: &mut Tx| run(s, tx, &path, action)
    };
    let starred = s.preferences.favorites.contains(path);
    let selected = s.editor.path.as_deref() == Some(path);
    let extension = path.extension().unwrap_or_default().to_string_lossy().to_uppercase();
    let icon = if recordings::is_image(path) { &icons::IMAGE } else { &icons::FILM };

    let (keys_path, keys_rows) = (path.clone(), rows.clone());
    let open = col()
        .key("open")
        .role("button")
        .label(format!("Open {name}"))
        .focusable(true)
        .w_full()
        .radius(6.0)
        .on_press_tx(act(Action::Open))
        .on_key(move |s: &mut State, event, tx| {
            let action = match event.key {
                Key::Delete => Action::Remove,
                Key::Function(2) => Action::Rename,
                Key::Command('c') => Action::CopyFile,
                _ => {
                    let Some(next) = neighbour(&keys_rows, i, &event.key) else { return false };
                    // The card's first focusable child: `Tx::focus` takes a key, not a path.
                    tx.focus(format!("capture-{next}"), true);
                    tx.scroll_into_view(format!("capture-{next}"));
                    return true;
                }
            };
            run(s, tx, &keys_path, action);
            true
        })
        .child(match s.thumbs.get(path) {
            Some(thumb) => {
                theme::thumb_tile(&thumb.pixels, thumb.duration.map(clock).as_deref(), selected)
            }
            None => theme::tile(icon, &extension, selected),
        });

    // An upload under way, done or failed always shows; the button to start one is an action.
    let upload = crate::rune_uploads::card_button(s, i, path);
    let idle = s.uploads.card(path, s.file_times.get(path).copied()) == Card::NotUploaded;
    let (upload_action, upload_state) = if idle { (upload, None) } else { (None, upload) };
    let menu_path = path.clone();
    let more = format!("more-{i}");
    let actions = row()
        .gap(1.0)
        .padding(2.0)
        .radius(7.0)
        .fill(theme::c(theme::DEEP).alpha(0.86))
        .pin(None, Some(6.0), Some(6.0), None)
        .group_opacity(0.0, 1.0)
        .children(upload_action)
        .child(
            Btn::icon_only(
                format!("favorite-{i}"),
                if starred { "Remove from favorites" } else { "Add to favorites" },
                if starred { &icons::STAR_FILLED } else { &icons::STAR },
            )
            .h(24.0)
            .checked(starred)
            .on(act(Action::Favorite))
            .build(),
        )
        .child(
            Btn::icon_only(
                format!("trash-{i}"),
                if is_reference(s, path) { "Remove from Library" } else { "Move to Trash" },
                &icons::TRASH,
            )
            .h(24.0)
            .on(act(Action::Remove))
            .build(),
        )
        .child(
            Btn::icon_only(more.clone(), "More actions", &icons::MORE)
                .h(24.0)
                .on(move |s, tx| open_menu(s, tx, &menu_path, more.clone()))
                .build(),
        );

    let secondary = path.clone();
    let mut card = col()
        .key(format!("capture-{i}"))
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .hover_group()
        .on_secondary_press(move |s: &mut State, at, tx| open_menu(s, tx, &secondary, at))
        .child(el().w_full().child(open).child(actions));
    if s.rename_path.as_ref() == Some(path) {
        return card.child(rename_field(s, i));
    }
    let mut meta = row().w_full().h(20.0).gap(8.0).center_y();
    if starred {
        meta = meta.child(theme::glyph(&icons::STAR_FILLED, 13.0, theme::c(theme::BUSY)));
    }
    meta = meta
        .child(
            text(title)
                .font(TITLE)
                .color(theme::c(theme::T1))
                .single_line()
                .truncate()
                .help_when_truncated(name)
                .grow(1.0)
                .min_w(0.0),
        )
        .children(upload_state)
        .child(text(stamp).font(STAMP).color(theme::c(theme::T3)).single_line());
    card = card.child(meta);
    card
}

fn rename_field(s: &State, i: usize) -> El {
    let input = theme::input("clip-name", "Name", &s.rename_text, |s| &mut s.rename_text).on_key(
        |s: &mut State, event, _| match event.key {
            Key::Enter => {
                s.rename_clip();
                true
            }
            Key::Escape => {
                s.rename_path = None;
                true
            }
            _ => false,
        },
    );
    col()
        .w_full()
        .gap(4.0)
        .child(
            row()
                .w_full()
                .gap(4.0)
                .center_y()
                .child(theme::field_shell(None, input).grow(1.0).min_w(0.0))
                .child(
                    Btn::icon_only(format!("save-rename-{i}"), "Save name", &icons::CHECK)
                        .on(|s, _| s.rename_clip())
                        .build(),
                )
                .child(
                    Btn::icon_only(format!("cancel-rename-{i}"), "Cancel", &icons::CLOSE)
                        .on(|s, _| s.rename_path = None)
                        .build(),
                ),
        )
        .children(
            s.rename_error
                .map(|error| theme::small(error).role("alert").color(theme::c(theme::REC_T))),
        )
}

const TRASH_PAGE_SIZE: usize = 100;

fn trash_view(s: &State) -> El {
    let total = s.recovery.len();
    let last = total.saturating_sub(1) / TRASH_PAGE_SIZE;
    let offset = s.trash_page.min(last) * TRASH_PAGE_SIZE;
    let scanning = s.trash_scan.is_some();
    let mut body = col().w_full();
    if let Some(error) = &s.trash_error {
        body = body.child(
            theme::small(error.clone()).wrap().role("alert").color(theme::c(theme::REC_T)).pb(12.0),
        );
    }
    if total == 0 && s.trash_error.is_none() {
        body = body.child(
            col()
                .w_full()
                .py(72.0)
                .gap(8.0)
                .items_center()
                .child(theme::glyph(&icons::TRASH, 28.0, theme::c(theme::T3)))
                .child(theme::h2(if scanning { "Looking in Trash…" } else { "Trash is empty" }).role("status"))
                .child(theme::small("Captures you delete are kept here until you restore them.")),
        );
    }
    for (i, entry) in s.recovery.iter().enumerate().skip(offset).take(TRASH_PAGE_SIZE) {
        let Some((source, _)) = entry.first() else {
            continue;
        };
        let moves = entry.clone();
        let folder = source.parent().map(recordings::plain_path).unwrap_or_default();
        let icon = if recordings::is_image(source) { &icons::IMAGE } else { &icons::FILM };
        body = body
            .child(
                row()
                    .key(format!("trashed-{i}"))
                    .w_full()
                    .gap(12.0)
                    .py(10.0)
                    .center_y()
                    .child(theme::glyph(icon, 18.0, theme::c(theme::T3)))
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .child(theme::t1(clip_title(s, source)).single_line().truncate())
                            .child(theme::small(folder).single_line().truncate_head()),
                    )
                    // The edits go back with the capture; say so where it isn't obvious.
                    .children((entry.len() > 1).then(|| theme::small("With edits")))
                    .child(
                        Btn::new(format!("restore-{i}"), "Restore")
                            .disabled(scanning || !s.jobs.is_empty())
                            .on(move |s, _| {
                                let mut moves = moves.clone();
                                s.job(move || {
                                    let message = match recordings::restore(&mut moves) {
                                        Ok(()) => "Restored capture.".into(),
                                        Err(error) => format!("Restore incomplete: {error:#}"),
                                    };
                                    Ok(JobResult::Restored(moves, message))
                                });
                            })
                            .build(),
                    ),
            )
            .child(theme::hr());
    }
    page()
        .child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    Btn::icon_only("trash-back", "Back to Library", &icons::BACK)
                        .on(|s, _| s.close_trash())
                        .build(),
                )
                .child(heading("Trash"))
                .child(theme::spacer())
                .child(
                    Btn::icon_only("trash-refresh", "Refresh Trash", &icons::RESCAN)
                        .disabled(scanning)
                        .on(|s, _| s.load_trash())
                        .build(),
                ),
        )
        .child(scroll(body))
        .children((total > TRASH_PAGE_SIZE).then(|| {
            pager("trash", offset, TRASH_PAGE_SIZE, total, |s, page| s.trash_page = page)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, KeyEvent, PopupEntry, Runtime};

    fn at(year: i32, month: u32, day: u32) -> Option<LocalTime> {
        Some(LocalTime { year, month, day, hour: 9, minute: 5, second: 0 })
    }

    /// A Library of six captures, two per row at this size.
    fn library() -> Runtime<State> {
        let mut state = State::with_headless(true);
        let now = SystemTime::now();
        // One moment for all, so that a run over midnight can't split them into two groups.
        for name in ["c.png", "b.mp4", "Replay 2026-12-22 14-02-11.mkv", "a.png", "e.mp4", "d.png"] {
            let path = state.preferences.folder.join(name);
            state.file_times.insert(path.clone(), now);
            state.files.push(path);
        }
        let mut rt = Runtime::new(state, crate::rune_ui::view, (700.0, 900.0), Env::new(true, 1.0));
        settle(&mut rt);
        rt
    }
    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
    }
    fn press(rt: &mut Runtime<State>, key: Key) {
        rt.key(KeyEvent { key, mods: Default::default() });
        settle(rt);
    }
    fn click(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("Missing element: {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }
    fn names(s: &State) -> Vec<String> {
        library_matches(s).iter().map(|&i| clip_title(s, &s.files[i])).collect()
    }

    #[test]
    fn captures_are_grouped_by_how_long_ago_they_were_made() {
        let now = at(2026, 1, 3);
        for (when, group, time) in [
            (at(2026, 1, 3), "Today", "09:05"),
            (at(2026, 1, 4), "Today", "09:05"), // A clock set back since.
            (at(2026, 1, 2), "Yesterday", "09:05"),
            (at(2025, 12, 28), "Last 7 days", "28 Dec 2025"),
            (at(2025, 12, 27), "December 2025", "27 Dec 2025"),
            (None, "Unknown date", ""),
        ] {
            assert_eq!((group_name(when, now).as_str(), stamp(when, now).as_str()), (group, time));
        }
        let now = at(2026, 12, 22);
        assert_eq!(group_name(at(2026, 11, 28), now), "November");
        assert_eq!(stamp(at(2026, 11, 28), now), "28 Nov 09:05");
    }

    #[test]
    fn the_grid_fits_its_window_from_the_first_frame() {
        assert_eq!([500.0, 700.0, 1200.0, 1920.0].map(columns), [1, 2, 3, 6]);
        let mut rt = library();
        let (left, _) = rt.find("capture-0/open").unwrap();
        let (right, _) = rt.find("capture-1/open").unwrap();
        assert!(right > left, "two cards share the first row");
        let state = std::mem::replace(&mut rt.state, State::with_headless(true));
        let mut fresh =
            Runtime::new(state, crate::rune_ui::view, (700.0, 900.0), Env::new(true, 1.0));
        fresh.frame(0.0);
        assert_eq!(fresh.find("capture-1/open").map(|(x, _)| x), Some(right), "no reflow");
    }

    #[test]
    fn arrows_follow_the_rows_on_screen() {
        let rows = vec![vec![0, 1, 2], vec![3], vec![4, 5]];
        for (from, key, to) in [
            (0, Key::Right, Some(1)),
            (2, Key::Right, Some(3)),
            (3, Key::Left, Some(2)),
            (0, Key::Left, None),
            (5, Key::Right, None),
            (2, Key::Down, Some(3)),
            (3, Key::Down, Some(4)),
            (5, Key::Up, Some(3)),
            (1, Key::Up, None),
            (4, Key::Down, None),
            (4, Key::Home, Some(0)),
            (0, Key::End, Some(5)),
            (0, Key::Enter, None),
            (9, Key::Right, None),
        ] {
            assert_eq!(neighbour(&rows, from, &key), to, "{key:?} from {from}");
        }
    }

    #[test]
    fn sorting_orders_the_grid_and_is_remembered() {
        let mut rt = library();
        let newest = names(&rt.state);
        click(&mut rt, "library-sort");
        rt.resolve_popup(Some("1")).unwrap();
        settle(&mut rt);
        assert_eq!(rt.state.preferences.library_sort, LibrarySort::Oldest);
        assert_eq!(names(&rt.state), newest.iter().rev().cloned().collect::<Vec<_>>());
        click(&mut rt, "library-sort");
        rt.resolve_popup(Some("2")).unwrap();
        settle(&mut rt);
        assert_eq!(names(&rt.state)[..3], ["a.png", "b.mp4", "c.png"]);
        let saved = serde_json::to_value(&rt.state.preferences).unwrap();
        assert_eq!(saved["library_sort"], "name");
        let later: Preferences = serde_json::from_str(r#"{"library_sort":"by_size"}"#).unwrap();
        assert_eq!(later.library_sort, LibrarySort::Newest, "an unknown order is not an error");
    }

    #[test]
    fn a_right_click_offers_what_the_capture_can_do() {
        let mut rt = library();
        let (x, y) = rt.find("capture-0/open").unwrap();
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle(&mut rt);
        let ids: Vec<String> = rt
            .popup_menu()
            .expect("a menu")
            .entries()
            .iter()
            .filter_map(|e| match e {
                PopupEntry::Item(item) => Some(item.id().to_owned()),
                _ => None,
            })
            .collect();
        assert_eq!(
            ids,
            ["open", "open-elsewhere", "copy-file", "copy-path", "reveal", "rename", "favorite", "remove"],
            "no upload action without a destination"
        );
        rt.resolve_popup(Some("favorite")).unwrap();
        settle(&mut rt);
        assert!(rt.state.preferences.favorites.contains(&rt.state.files[0]));

        // The same menu from the button, for whoever doesn't right-click.
        click(&mut rt, "more-0");
        assert!(rt.popup_menu().is_some());
        rt.resolve_popup(None).unwrap();
        settle(&mut rt);
        rt.state.preferences.features.set(Feature::ImageEditing, false);
        assert!(!menu(&rt.state, Path::new("c.png")).find("open").unwrap().is_enabled());
        assert!(menu(&rt.state, Path::new("b.mp4")).find("open").unwrap().is_enabled());
    }

    #[test]
    fn a_focused_capture_takes_arrows_and_f2() {
        let mut rt = library();
        rt.update(|_, tx| tx.focus("capture-0", true));
        settle(&mut rt);
        press(&mut rt, Key::Right);
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Function(2));
        assert_eq!(rt.state.rename_path.as_ref(), Some(&rt.state.files[3]));
    }

    #[test]
    fn dropped_files_join_the_library_where_they_are() {
        let mut rt = library();
        let at = rt.find("capture-3/open");
        let video = PathBuf::from("/elsewhere/shadowplay.mp4");
        rt.drag_files(vec![video.clone()], at);
        settle(&mut rt);
        assert!(rt.state.library_drop, "the page shows it takes the drop");
        rt.drop_files(vec![video.clone(), PathBuf::from("/elsewhere/notes.txt")], at);
        settle(&mut rt);
        assert!(!rt.state.library_drop);
        assert_eq!(rt.state.preferences.imported_files.iter().collect::<Vec<_>>(), [&video]);
        assert_eq!(rt.state.notice, "Added 1 file to your Library.");
        rt.state.dismiss_notice();
        assert!(rt.state.notice.starts_with("Only images and videos"), "the text file is accounted for");

        rt.state.dismiss_notice();
        let inside = rt.state.files[0].clone();
        import(&mut rt.state, &[video.clone(), inside]);
        assert_eq!(rt.state.preferences.imported_files.len(), 1, "nothing is listed twice");
        assert_eq!(rt.state.notice, "Already in your Library.");
    }

    #[test]
    fn an_empty_library_says_how_to_start_and_a_failed_search_how_to_go_back() {
        let mut rt = Runtime::new(
            State::with_headless(true),
            crate::rune_ui::view,
            (1200.0, 800.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        assert!(rt.find("library-previous").is_none(), "no pager for nothing");
        click(&mut rt, "library-capture");
        assert!(rt.state.page == Page::Capture);

        let mut rt = library();
        rt.state.search = TextEdit::new("nothing like this");
        rt.state.filter = LibraryFilter::Favorites;
        rt.invalidate();
        settle(&mut rt);
        click(&mut rt, "library-clear");
        assert_eq!(library_matches(&rt.state).len(), 6);
    }

    #[test]
    fn the_pager_appears_with_a_second_page() {
        let mut state = State::with_headless(true);
        state.files = (0..101).map(|i| PathBuf::from(format!("{i}.png"))).collect();
        let mut rt = Runtime::new(state, crate::rune_ui::view, (1200.0, 800.0), Env::new(true, 1.0));
        settle(&mut rt);
        click(&mut rt, "library-next");
        assert_eq!(library_offset(&rt.state, 101), 100);
        click(&mut rt, "library-previous");
        assert_eq!(library_offset(&rt.state, 101), 0);
    }

    #[test]
    fn a_saved_capture_can_be_opened_from_its_toast() {
        let mut rt = library();
        let path = rt.state.files[0].clone();
        rt.state.finalized_capture(path.clone(), None);
        rt.state.notify(NoticeKind::Success, recordings::saved_message(&path));
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("notice-reveal").is_some());
        click(&mut rt, "notice-open");
        assert!(rt.state.page == Page::Editor);
        assert!(rt.state.notice.is_empty() || rt.find("notice-open").is_none());

        rt.state.notify(NoticeKind::Success, "Something else");
        rt.invalidate();
        settle(&mut rt);
        assert!(rt.find("notice-open").is_none(), "only for the file it names");
    }
}
