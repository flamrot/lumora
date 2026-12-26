use super::{
    card, label_font, numeric, numeric_job, section_heading, section_strip, selectable_button,
    semibold, widgets, ACCENT, CONTROL_RADIUS, ERROR, INSET, MUTED, TEXT,
};
use crate::audio::{self, Device, Snapshot};
use crate::clips::{self, library, Status};
use crate::clips_types::{
    ClipCodec, ClipQuality, ClipResolution, ClipsConfig, ReplayMode, SoundSource,
};
use crate::config::Config;
use crate::shared::Handle;
use eframe::egui::{self, vec2, Align, ComboBox, Layout, RichText, Ui};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

const SCAN_INTERVAL: Duration = Duration::from_secs(5);
const CONFIRM_TIME: Duration = Duration::from_secs(3);
const PAGE_SIZE: usize = 30;
const THUMB_SIZE: egui::Vec2 = vec2(96.0, 54.0);
const LABEL_WIDTH: f32 = 72.0;
const AUDIO_PICKER_WIDTH: f32 = 216.0;
const FOLDER_BUTTON_WIDTH: f32 = 56.0;
const GAME_SOUND_TOOLTIP: &str = "Only the game in front; voice chat and music are left out";
pub const SAVE_KEY: &str = "Ctrl+Shift+F8";
pub const RECORD_KEY: &str = "Ctrl+Shift+F7";

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum DateFilter {
    Today,
    Week,
    Month,
    #[default]
    All,
}

impl DateFilter {
    const OPTIONS: [(Self, &'static str); 4] = [
        (Self::Today, "Today"),
        (Self::Week, "Last 7 days"),
        (Self::Month, "This month"),
        (Self::All, "All"),
    ];
}

struct Thumbnail {
    modified: SystemTime,
    size: u64,
    file_id: Option<library::FileId>,
    texture: Option<egui::TextureHandle>,
}

#[derive(Default)]
pub struct ClipsPanel {
    /// Row whose first control takes keyboard focus (after "Show more").
    focus_row: Option<usize>,
    /// Height of one clip row (measured), so off-screen rows are just space.
    row_height: f32,
    last_pass: Option<u64>,
    folder: Option<PathBuf>,
    last_scan: Option<(Instant, u64)>,
    entries: Vec<library::Clip>,
    games: BTreeMap<String, usize>,
    game_filter: Option<String>,
    date_filter: DateFilter,
    matching: Vec<usize>,
    matching_size: u64,
    extra_rows: usize,
    selecting: bool,
    /// Selected clips: path -> (size, modified), so a file replaced at the
    /// same path is never carried over into a bulk delete.
    selected: HashMap<PathBuf, Ident>,
    confirm_selection: bool,
    thumbnails: HashMap<PathBuf, Thumbnail>,
    worker: Option<LibraryWorker>,
    /// Pending single delete: the clip (by path and identity) and when it expires.
    confirm: Option<(PathBuf, Instant, Ident)>,
    deleting: Option<(Vec<DeleteItem>, bool)>,
    library_error: Option<String>,
}

impl ClipsPanel {
    pub fn show(&mut self, ui: &mut Ui, cfg: &Config, shared: &Handle) {
        let status = clips::status();
        if status.running || status.recording_since.is_some() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }

        // The app only draws this panel on the Clips tab. A skipped pass means it was left.
        let pass = ui.ctx().cumulative_pass_nr();
        let opened = self
            .last_pass
            .replace(pass)
            .is_none_or(|last| pass.saturating_sub(last) > 1);
        let folder = clips::folder(&cfg.clips);
        let folder_changed = self.folder.as_deref() != Some(&folder);
        if folder_changed {
            self.folder = Some(folder.clone());
            self.game_filter = None;
            self.replace_entries(Vec::new());
            self.extra_rows = 0;
            self.library_error = None;
        }
        if opened || folder_changed {
            self.last_scan = None;
            self.confirm = None;
            // Back on the tab: re-arm nothing; the selection stays for review.
            self.confirm_selection = false;
            if self.worker.is_none() {
                self.worker = LibraryWorker::start(ui.ctx().clone()).ok();
                self.library_error = self.worker.is_none().then(|| "Couldn’t load clips.".into());
            }
        }

        let mut settings = cfg.clips.clone();
        replay_card(ui, &mut settings, &status);
        ui.add_space(10.0);
        let audio = audio::latest();
        quality_card(ui, &mut settings, &folder, audio.as_deref());
        if settings != cfg.clips {
            shared.lock().update(|cfg| cfg.clips = settings);
        }

        self.collect_results(ui.ctx(), &folder);
        self.update_library(&folder, status.library_rev);
        ui.add_space(10.0);
        self.show_library(ui);
    }

    fn collect_results(&mut self, ctx: &egui::Context, folder: &Path) {
        let Some(worker) = &mut self.worker else {
            return;
        };
        let result = match worker.results.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.worker = None;
                self.deleting = None;
                self.library_error = Some("Couldn’t load clips.".into());
                return;
            }
        };
        worker.busy = false;
        match result {
            LibraryResult::Scan(path, entries) if path == folder => {
                self.replace_entries(entries);
            }
            LibraryResult::Thumbnail(path, image) => {
                if let Some(clip) = self.entries.iter().find(|clip| clip.path == path) {
                    let texture = image.map(|image| {
                        ctx.load_texture(
                            path.to_string_lossy(),
                            image,
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    self.thumbnails.insert(
                        path,
                        Thumbnail {
                            modified: clip.modified,
                            size: clip.size,
                            file_id: clip.file_id,
                            texture,
                        },
                    );
                }
            }
            LibraryResult::Delete { deleted, failed, unverified, kept } => {
                self.deleting = None;
                if !deleted.is_empty() {
                    let mut entries = std::mem::take(&mut self.entries);
                    entries.retain(|clip| !deleted.contains(&clip.path));
                    self.replace_entries(entries);
                }
                // A clip left under its temporary name is said so, with where.
                if !kept.is_empty() {
                    let n = kept.len();
                    self.library_error = Some(format!(
                        "{n} not deleted; left in the clips folder with \"(deleting …)\" in the name (the old name was taken)."
                    ));
                    self.last_scan = None;
                    return;
                }
                self.library_error = match (failed, unverified) {
                    (0, 0) => None,
                    (0, n) => Some(format!("{n} not deleted: delete these clips one at a time.")),
                    (f, 0) => Some(format!("{f} not deleted.")),
                    (f, n) => Some(format!("{} not deleted ({n} need to be deleted one at a time).", f + n)),
                };
                self.last_scan = None;
            }
            _ => {}
        }
    }

    fn update_library(&mut self, folder: &Path, rev: u64) {
        let Some(worker) = &mut self.worker else {
            return;
        };
        if let Some((paths, sent)) = &mut self.deleting {
            if !*sent && !worker.busy {
                *sent = worker.request(LibraryJob::Delete(paths.clone()));
            }
        } else if self
            .last_scan
            .is_none_or(|(when, previous)| rev != previous || when.elapsed() >= SCAN_INTERVAL)
            && worker.request(LibraryJob::Scan(folder.to_owned()))
        {
            self.last_scan = Some((Instant::now(), rev));
        }
    }

    fn replace_entries(&mut self, entries: Vec<library::Clip>) {
        let mut thumbnails = std::mem::take(&mut self.thumbnails);
        self.games.clear();
        for clip in &entries {
            if let Some((path, thumbnail)) = thumbnails.remove_entry(&clip.path) {
                if thumbnail.modified == clip.modified && thumbnail.size == clip.size && thumbnail.file_id == clip.file_id {
                    self.thumbnails.insert(path, thumbnail);
                }
            }
            if let Some(count) = self.games.get_mut(&clip.game) {
                *count += 1;
            } else {
                self.games.insert(clip.game.clone(), 1);
            }
        }
        self.entries = entries;
        self.apply_filters();
    }

    fn apply_filters(&mut self) {
        let now = SystemTime::now();
        let today = match self.date_filter {
            DateFilter::Today | DateFilter::Month => library::local_date(now),
            _ => None,
        };
        let mut selected = std::mem::take(&mut self.selected);
        let selected_count = selected.len();
        self.matching.clear();
        self.matching_size = 0;
        for (index, clip) in self.entries.iter().enumerate() {
            if self
                .game_filter
                .as_ref()
                .is_some_and(|game| *game != clip.game)
            {
                continue;
            }
            let in_range = match self.date_filter {
                DateFilter::All => true,
                DateFilter::Week => {
                    clip.modified >= now - Duration::from_secs(7 * 86400) && clip.modified <= now
                }
                DateFilter::Today => {
                    today.is_some_and(|date| library::local_date(clip.modified) == Some(date))
                }
                DateFilter::Month => today.is_some_and(|(year, month, _)| {
                    library::local_date(clip.modified)
                        .is_some_and(|(y, m, _)| (y, m) == (year, month))
                }),
            };
            if in_range {
                self.matching.push(index);
                self.matching_size = self.matching_size.saturating_add(clip.size);
                if let Some((path, id)) = selected.remove_entry(&clip.path) {
                    if id == ident(clip) {
                        self.selected.insert(path, id);
                    }
                }
            }
        }
        if self.selected.len() != selected_count {
            self.confirm_selection = false;
        }
    }

    fn show_library(&mut self, ui: &mut Ui) {
        section_strip(ui, "Clips", |ui| {
            if ui
                .add(selectable_button("Select", self.selecting).min_size(vec2(60.0, 0.0)))
                .clicked()
            {
                self.selecting = !self.selecting;
                self.selected.clear();
                self.confirm_selection = false;
                self.confirm = None;
            }
            let total = format!(
                "{} · {}",
                self.matching.len(),
                file_size(self.matching_size)
            );
            ui.add(egui::Label::new(numeric(total.clone(), 12.0).color(MUTED)).truncate())
                .on_hover_text(total);
        });
        self.show_filters(ui);
        if self.selecting {
            self.show_selection(ui);
        }
        if self.library_error.is_some() || self.matching.is_empty() {
            let (message, color) = if let Some(error) = &self.library_error {
                (error.as_str(), ERROR)
            } else if !self.entries.is_empty() {
                ("No matching clips.", MUTED)
            } else if self.worker.as_ref().is_some_and(|worker| worker.busy) {
                ("Loading clips…", MUTED)
            } else {
                ("No clips yet.", MUTED)
            };
            card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.label(RichText::new(message).color(color));
            });
        }
        if self.matching.is_empty() {
            return;
        }

        if let Some((_, deadline, _)) = &self.confirm {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                self.confirm = None;
            } else {
                ui.ctx().request_repaint_after(remaining);
            }
        }
        let mut thumbnail = None;
        let mut action = None;
        let mut visible: Vec<PathBuf> = Vec::new();
        let row_limit = PAGE_SIZE.saturating_add(self.extra_rows);
        let keyboard = ui.ctx().memory(|m| m.focused().is_some());
        for (shown_rows, &index) in self.matching.iter().take(row_limit).enumerate() {
            let clip = &self.entries[index];
            // Off-screen rows only reserve their space (no widgets built).
            // (Only beyond the first page, so the usual list keeps full
            // keyboard navigation.)
            // While anything has keyboard focus every row is built, so Tab
            // reaches all of them.
            if self.row_height > 0.0 && shown_rows >= PAGE_SIZE && !keyboard {
                let rect = egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), self.row_height));
                if !ui.is_rect_visible(rect) {
                    ui.allocate_space(vec2(ui.available_width(), self.row_height));
                    continue;
                }
            }
            let confirming = self
                .confirm
                .as_ref()
                // A different file now at this path does not inherit the confirm.
                .is_some_and(|(path, _, id)| *path == clip.path && *id == ident(clip));
            let cached = self.thumbnails.get(&clip.path);
            let blocked = self.deleting.is_some() || self.worker.is_none();
            let row = ui.push_id(&clip.path, |ui| {
                clip_row(
                    ui,
                    clip,
                    cached.and_then(|preview| preview.texture.as_ref()),
                    confirming,
                    blocked,
                    self.selecting
                        .then(|| self.selected.contains_key(&clip.path)),
                    self.focus_row == Some(shown_rows),
                )
            });
            if self.focus_row == Some(shown_rows) {
                self.focus_row = None;
            }
            if row.inner {
                action = Some((index, confirming));
            }
            self.row_height = row.response.rect.height();
            if ui.is_rect_visible(row.response.rect) {
                visible.push(clip.path.clone());
                if thumbnail.is_none() && cached.is_none() {
                    thumbnail = Some(&clip.path);
                }
            }
        }
        // Bounded GPU memory: keep every preview of the first page, beyond
        // that only the ones on screen.
        if self.thumbnails.len() > PAGE_SIZE {
            let mut keep: HashSet<&PathBuf> = visible.iter().collect();
            keep.extend(self.matching.iter().take(PAGE_SIZE).map(|&i| &self.entries[i].path));
            self.thumbnails.retain(|path, _| keep.contains(path));
        }
        let more = (self.matching.len() > row_limit).then(|| follow(ui.add(secondary_button("Show more", ui.available_width()))));
        if let Some(more) = more.filter(|m| m.clicked()) {
            // Keyboard: carry on into the newly shown rows.
            if more.has_focus() {
                self.focus_row = Some(row_limit);
            }
            self.extra_rows += PAGE_SIZE;
            ui.ctx().request_repaint();
        }
        if let Some((index, confirming)) = action {
            let clip = &self.entries[index];
            if self.selecting {
                if self.selected.remove(&clip.path).is_none() {
                    self.selected.insert(clip.path.clone(), ident(clip));
                }
                self.confirm_selection = false;
            } else if confirming {
                self.confirm = None;
                self.queue_delete(vec![(clip.path.clone(), clip.size, clip.modified, clip.file_id, false)]);
            } else {
                self.confirm = Some((clip.path.clone(), Instant::now() + CONFIRM_TIME, ident(clip)));
            }
            ui.ctx().request_repaint();
        } else if self.deleting.is_none() {
            if let (Some(worker), Some(path)) = (&mut self.worker, thumbnail) {
                worker.request(LibraryJob::Thumbnail(path.clone()));
            }
        }
    }

    fn show_filters(&mut self, ui: &mut Ui) {
        let mut next_game = self.game_filter.as_deref();
        let mut next_date = self.date_filter;
        ui.horizontal(|ui| {
            let width = widgets::column_width(ui, 2);
            let selected = next_game.map_or_else(
                || "All games".into(),
                |game| game_label(game, self.games.get(game).copied().unwrap_or_default()),
            );
            picker(ui, "clip-game", &selected, width, |ui| {
                if ui
                    .selectable_label(next_game.is_none(), "All games")
                    .clicked()
                {
                    next_game = None;
                }
                for (game, &count) in &self.games {
                    let label = game_label(game, count);
                    if ui
                        .selectable_label(next_game == Some(game), &label)
                        .on_hover_text(label)
                        .clicked()
                    {
                        next_game = Some(game);
                    }
                }
            });

            let selected = DateFilter::OPTIONS
                .iter()
                .find(|(value, _)| *value == next_date)
                .unwrap()
                .1;
            picker(ui, "clip-date", selected, width, |ui| {
                for (value, label) in DateFilter::OPTIONS {
                    ui.selectable_value(&mut next_date, value, label);
                }
            });
        });
        if next_game != self.game_filter.as_deref() || next_date != self.date_filter {
            self.game_filter = next_game.map(str::to_owned);
            self.date_filter = next_date;
            self.extra_rows = 0;
            self.confirm = None;
            self.confirm_selection = false;
            self.apply_filters();
            ui.ctx().request_repaint();
        }
    }

    fn show_selection(&mut self, ui: &mut Ui) {
        let count = self.selected.len();
        let busy = self.deleting.is_some();
        if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.confirm_selection = false;
        }
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                if self.confirm_selection {
                    if ui.add(secondary_button("Confirm", 64.0)).clicked() {
                        let mut paths: Vec<DeleteItem> = self
                            .matching
                            .iter()
                            .filter_map(|&index| {
                                let path = &self.entries[index].path;
                                self.selected.get(path).map(|&(size, modified, id)| (path.clone(), size, modified, id, true))
                            })
                            .collect();
                        // One chosen clip follows the single-delete rules.
                        if paths.len() == 1 {
                            paths[0].4 = false;
                        }
                        self.queue_delete(paths);
                        self.confirm_selection = false;
                        ui.ctx().request_repaint();
                    }
                    if ui.add(secondary_button("Cancel", 56.0)).clicked() {
                        self.confirm_selection = false;
                    }
                    ui.add(
                        egui::Label::new(
                            numeric(format!("Delete {count} clips?"), 13.0).color(ERROR),
                        )
                        .truncate(),
                    );
                } else {
                    if ui
                        .add_enabled(
                            !busy && count < self.matching.len(),
                            secondary_button("Select all", 66.0),
                        )
                        .clicked()
                    {
                        self.selected.extend(self.matching.iter().map(|&index| {
                            let clip = &self.entries[index];
                            (clip.path.clone(), ident(clip))
                        }));
                    }
                    if ui
                        .add_enabled(!busy && count > 0, secondary_button("Clear", 44.0))
                        .clicked()
                    {
                        self.selected.clear();
                    }
                    let delete = if busy {
                        "Deleting…".into()
                    } else {
                        format!("Delete ({count})")
                    };
                    if ui
                        .add_enabled(
                            !busy && count > 0 && self.worker.is_some(),
                            secondary_button(delete.clone(), 84.0),
                        )
                        .on_hover_text(delete)
                        .clicked()
                    {
                        self.confirm_selection = true;
                    }
                    let size = self.selected.values().map(|(size, _, _)| *size).fold(0, u64::saturating_add);
                    let summary = format!("{} selected · {}", self.selected.len(), file_size(size));
                    ui.add(
                        egui::Label::new(numeric(summary.clone(), 12.0).color(MUTED)).truncate(),
                    )
                    .on_hover_text(summary);
                }
            });
        });
    }

    fn queue_delete(&mut self, paths: Vec<DeleteItem>) {
        self.library_error = None;
        // Hand it to the worker right away (its queue runs jobs in order), so
        // a confirmed delete happens even if the user leaves the tab.
        let sent = self.worker.as_mut().is_some_and(|w| {
            let ok = w.jobs.send(LibraryJob::Delete(paths.clone())).is_ok();
            w.busy |= ok;
            ok
        });
        self.deleting = Some((paths, sent));
    }
}

/// A clip to delete, with the size and time it had when the user chose it.
/// The last field is true for a bulk delete (needs a strong file id).
type DeleteItem = (PathBuf, u64, SystemTime, Option<library::FileId>, bool);
/// What makes a selected clip "the same file": size, time and file id.
type Ident = (u64, SystemTime, Option<library::FileId>);

fn ident(clip: &library::Clip) -> Ident {
    (clip.size, clip.modified, clip.file_id)
}

enum LibraryJob {
    Scan(PathBuf),
    Thumbnail(PathBuf),
    Delete(Vec<DeleteItem>),
}

enum LibraryResult {
    Scan(PathBuf, Vec<library::Clip>),
    Thumbnail(PathBuf, Option<egui::ColorImage>),
    Delete {
        deleted: HashSet<PathBuf>,
        failed: usize,
        /// On drives without reliable file ids (FAT): delete one at a time.
        unverified: usize,
        /// Not deleted and left under a temporary " (deleting …)" name.
        kept: Vec<PathBuf>,
    },
}

struct LibraryWorker {
    jobs: Sender<LibraryJob>,
    results: Receiver<LibraryResult>,
    busy: bool,
}

impl LibraryWorker {
    fn start(ctx: egui::Context) -> std::io::Result<Self> {
        let (jobs, requests) = mpsc::channel();
        let (replies, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("clip-library".into())
            .spawn(move || {
                while let Ok(job) = requests.recv() {
                    let result = match job {
                        LibraryJob::Scan(path) => {
                            let entries = library::list(&path);
                            LibraryResult::Scan(path, entries)
                        }
                        LibraryJob::Thumbnail(path) => {
                            let image = library::thumbnail(&path, THUMB_SIZE.x as i32).map(
                                |(w, h, rgba)| {
                                    egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba)
                                },
                            );
                            LibraryResult::Thumbnail(path, image)
                        }
                        LibraryJob::Delete(paths) => {
                            let mut deleted = HashSet::new();
                            let mut failed = 0;
                            let mut unverified = 0;
                            let mut kept = Vec::new();
                            for (path, size, modified, id, bulk) in paths {
                                match id {
                                    // Couldn't read the file's identity at all.
                                    None => {
                                        failed += 1;
                                        continue;
                                    }
                                    // FAT-style id: fine for a clip the user picked
                                    // on its own, never for a bulk delete.
                                    Some(i) if bulk && !library::strong_id(&i) => {
                                        unverified += 1;
                                        continue;
                                    }
                                    _ => {}
                                }
                                // Checked and recycled through one handle: never a
                                // different file that has since taken this name.
                                let Some(id) = id else { continue };
                                match library::recycle_verified(&path, size, modified, id, bulk) {
                                    library::Deleted::Yes => {
                                        deleted.insert(path);
                                    }
                                    library::Deleted::Failed => failed += 1,
                                    // Skipped or declined in Windows' prompt: that clip
                                    // stays, the rest of the batch goes on.
                                    library::Deleted::Cancelled => failed += 1,
                                    // Not deleted; still in the folder under a
                                    // temporary name (shown without the tag).
                                    library::Deleted::KeptRenamed => kept.push(path),
                                    library::Deleted::OneAtATime => unverified += 1,
                                }
                            }
                            LibraryResult::Delete { deleted, failed, unverified, kept }
                        }
                    };
                    if replies.send(result).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            })?;
        Ok(Self {
            jobs,
            results,
            busy: false,
        })
    }

    // Keep one request in flight so a scan or delete can take priority over previews.
    fn request(&mut self, job: LibraryJob) -> bool {
        if self.busy {
            return false;
        }
        self.busy = self.jobs.send(job).is_ok();
        self.busy
    }
}

fn replay_card(ui: &mut Ui, cfg: &mut ClipsConfig, status: &Status) {
    section_strip(ui, "Replay", |ui| {
        if status.hotkeys_ok {
            ui.label(RichText::new(SAVE_KEY).font(label_font(12.0)).color(MUTED))
                .on_hover_text("Save clip");
        }
        if status.saving > 0 {
            ui.label(RichText::new("Saving…").font(label_font(12.0)).color(MUTED));
        }
    });
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        capture_status(ui, cfg, status);
        segments(
            ui,
            "Mode",
            &mut cfg.mode,
            &[
                ("Off", ReplayMode::Off),
                ("In games", ReplayMode::InGames),
                ("Always", ReplayMode::Always),
            ],
        );
        segments(
            ui,
            "Clip length",
            &mut cfg.seconds,
            &[("15 s", 15), ("30 s", 30), ("1 min", 60), ("2 min", 120)],
        );

        ui.horizontal(|ui| {
            let width = widgets::column_width(ui, 2);
            if ui
                .add_enabled(
                    status.running,
                    selectable_button("Save clip", status.running)
                        .min_size(vec2(width, 0.0))
                        .truncate(),
                )
                .clicked()
            {
                clips::save_clip();
            }

            let (label, color) = if let Some(since) = status.recording_since {
                let elapsed = since.elapsed().as_secs();
                (
                    format!("Stop · {}:{:02}", elapsed / 60, elapsed % 60),
                    ERROR,
                )
            } else {
                ("Record".to_owned(), TEXT)
            };
            let text = numeric_job(ui, &label, label_font(14.0), color);
            let mut record = ui.add(
                selectable_button(text, false)
                    .min_size(vec2(ui.available_width(), 0.0))
                    .truncate(),
            );
            if status.hotkeys_ok {
                record = record.on_hover_text(RECORD_KEY);
            }
            if record.clicked() {
                clips::toggle_record();
            }
        });
        if !status.hotkeys_ok {
            ui.label(
                RichText::new(if cfg!(windows) {
                    "Another app may be using the clip hotkeys."
                } else {
                    "Global hotkeys aren't available here yet; use the buttons."
                })
                    .small()
                    .color(MUTED),
            );
        }
    });
}

fn capture_status(ui: &mut Ui, cfg: &ClipsConfig, status: &Status) {
    let (message, color) = if let Some(error) = &status.error {
        (error.clone(), ERROR)
    } else if status.starting {
        ("Starting…".to_owned(), MUTED)
    } else if status.running {
        let mut line = if cfg.mode == ReplayMode::Off {
            if status.recording_since.is_some() {
                "Recording"
            } else {
                "Capture on"
            }
            .to_owned()
        } else {
            let seconds = f64::from(status.buffered)
                .floor()
                .min(f64::from(cfg.seconds));
            format!("Replay on · {} buffered", clips::fmt_secs(seconds))
        };
        if status.height > 0 {
            line.push_str(&format!(" · {}p", status.height));
            if status.fps > 0.0 {
                line.push_str(&format!("{:.0}", status.fps));
            }
        }
        if !status.encoder.is_empty() {
            line.push_str(" · ");
            line.push_str(&encoder_label(&status.encoder));
        }
        (line, TEXT)
    } else if cfg.mode == ReplayMode::InGames {
        ("Waiting for a game".to_owned(), MUTED)
    } else {
        ("Off".to_owned(), MUTED)
    };
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(8.0, 16.0), egui::Sense::hover());
        let dot = if color == TEXT { ACCENT } else { color };
        ui.painter().circle_filled(rect.center(), 3.0, dot);
        ui.add(egui::Label::new(numeric_job(ui, &message, label_font(14.0), color)).truncate())
            .on_hover_text(
                if status.running && status.error.is_none() && !status.encoder.is_empty() {
                    format!("{message}\n{}", status.encoder)
                } else {
                    message
                },
            );
    });
}

fn encoder_label(encoder: &str) -> String {
    let name = encoder.to_ascii_lowercase();
    let vendor = if name.contains("amd") {
        "AMD"
    } else if name.contains("nvidia") || name.contains("nvenc") {
        "NVIDIA"
    } else if name.contains("intel") || name.contains("quicksync") {
        "Intel"
    } else {
        return encoder.to_owned();
    };
    let codec = encoder.split_whitespace().last().unwrap_or_default();
    format!("{vendor} {codec}")
}

fn quality_card(ui: &mut Ui, cfg: &mut ClipsConfig, folder: &Path, audio: Option<&Snapshot>) {
    section_heading(ui, "Capture quality");
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        segments(
            ui,
            "Resolution",
            &mut cfg.resolution,
            &[
                ("Native", ClipResolution::Native),
                ("1080p", ClipResolution::P1080),
                ("720p", ClipResolution::P720),
            ],
        );
        segments(ui, "FPS", &mut cfg.fps, &[("30", 30), ("60", 60)]);
        segments(
            ui,
            "Quality",
            &mut cfg.quality,
            &[
                ("Standard", ClipQuality::Standard),
                ("High", ClipQuality::High),
                ("Max", ClipQuality::Max),
            ],
        );
        segments(
            ui,
            "Codec",
            &mut cfg.codec,
            &[("H.264", ClipCodec::H264), ("HEVC", ClipCodec::Hevc)],
        );
        // Source changes apply to the next capture: lock them while recording.
        let locked = crate::clips::status().recording_since.is_some();
        audio_rows(ui, cfg, audio, locked);
        ui.horizontal(|ui| {
            label_column(ui, "Folder");
            let path = folder.to_string_lossy();
            let width =
                (ui.available_width() - FOLDER_BUTTON_WIDTH - ui.spacing().item_spacing.x).max(0.0);
            ui.allocate_ui_with_layout(
                vec2(width, ui.spacing().interact_size.y),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_width(width);
                    ui.add(egui::Label::new(RichText::new(path.as_ref()).color(MUTED)).truncate())
                        .on_hover_text(path.as_ref());
                },
            );
            if ui
                .add(secondary_button("Open", FOLDER_BUTTON_WIDTH))
                .on_hover_text("Open clips folder")
                .clicked()
            {
                library::open_folder(folder);
            }
        });
    });
}

fn audio_rows(ui: &mut Ui, cfg: &mut ClipsConfig, audio: Option<&Snapshot>, locked: bool) {
    // Linux records the output device's whole mix; it can't pick one app.
    let per_app = cfg!(any(windows, target_os = "macos"));
    if !per_app {
        cfg.sound = SoundSource::All;
    }
    ui.horizontal(|ui| {
        let label = label_column(ui, "Sound");
        ui.add_enabled_ui(cfg.game_audio && !locked, |ui| {
            if per_app {
                sound_picker(ui, &mut cfg.sound, audio).labelled_by(label.id);
            } else {
                ui.label("All PC sound").labelled_by(label.id);
            }
        });
        ui.checkbox(&mut cfg.game_audio, "On").labelled_by(label.id);
    });
    // macOS records the whole system mix, whatever the output device.
    if cfg.sound == SoundSource::All && !cfg!(target_os = "macos") {
        ui.horizontal(|ui| {
            let label = label_column(ui, "Output");
            ui.add_enabled_ui(cfg.game_audio && !locked, |ui| {
                let devices = audio.map_or(&[][..], |audio| audio.outputs.as_slice());
                device_picker(ui, "output", &mut cfg.output_device, devices).labelled_by(label.id);
            });
        });
    }
    ui.horizontal(|ui| {
        let label = label_column(ui, "Mic");
        ui.add_enabled_ui(cfg.mic && !locked, |ui| {
            let devices = audio.map_or(&[][..], |audio| audio.inputs.as_slice());
            device_picker(ui, "mic", &mut cfg.mic_device, devices).labelled_by(label.id);
        });
        ui.checkbox(&mut cfg.mic, "On").labelled_by(label.id);
    });
}

fn sound_picker(
    ui: &mut Ui,
    selected: &mut SoundSource,
    audio: Option<&Snapshot>,
) -> egui::Response {
    let mut apps: Vec<_> = audio
        .into_iter()
        .flat_map(|audio| &audio.apps)
        .filter(|app| app.has_output && app.key != "system")
        .filter_map(|app| {
            let exe = app.key.rsplit(['\\', '/']).next()?;
            (!exe.is_empty()).then_some((exe, app))
        })
        .collect();
    // Keep the menu order independent of which apps are currently playing.
    apps.sort_by_key(|(_, app)| (&app.name, &app.key));
    let (name, missing_app) = match &*selected {
        SoundSource::All => ("All PC sound", false),
        SoundSource::Game => ("Game only", false),
        SoundSource::App(exe) => apps
            .iter()
            .find(|(name, _)| name == exe)
            .map_or((exe.as_str(), true), |(_, app)| (app.name.as_str(), false)),
    };
    let mut next = None;
    let response = picker(ui, "sound", name, AUDIO_PICKER_WIDTH, |ui| {
        if ui
            .selectable_label(*selected == SoundSource::All, "All PC sound")
            .clicked()
        {
            next = Some(SoundSource::All);
        }
        if ui
            .selectable_label(*selected == SoundSource::Game, "Game only")
            .on_hover_text(GAME_SOUND_TOOLTIP)
            .clicked()
        {
            next = Some(SoundSource::Game);
        }
        if missing_app {
            ui.selectable_label(true, name).on_hover_text(name);
        }
        for (exe, app) in apps {
            let current = matches!(&*selected, SoundSource::App(saved) if saved == exe);
            let response = ui.push_id(&app.key, |ui| ui.selectable_label(current, &app.name));
            if response.inner.on_hover_text(&app.name).clicked() {
                next = Some(SoundSource::App(exe.to_owned()));
            }
        }
    })
    .on_hover_text(if *selected == SoundSource::Game {
        GAME_SOUND_TOOLTIP
    } else {
        name
    });
    if let Some(next) = next {
        *selected = next;
    }
    response
}

fn device_picker(
    ui: &mut Ui,
    id: &str,
    selected: &mut Option<String>,
    devices: &[Device],
) -> egui::Response {
    let default = devices.iter().find(|device| device.is_default).map_or_else(
        || "Default".to_owned(),
        |device| format!("Default ({})", device.name),
    );
    let mut next = selected.as_deref();
    let name = next.map_or(default.as_str(), |id| {
        devices
            .iter()
            .find(|device| device.id == id)
            .map_or("Unavailable", |device| device.name.as_str())
    });
    let response = picker(ui, id, name, AUDIO_PICKER_WIDTH, |ui| {
        if ui
            .selectable_label(next.is_none(), &default)
            .on_hover_text(&default)
            .clicked()
        {
            next = None;
        }
        for device in devices {
            let id = Some(device.id.as_str());
            let response = ui.push_id(&device.id, |ui| {
                ui.selectable_label(next == id, &device.name)
            });
            if response.inner.on_hover_text(&device.name).clicked() {
                next = id;
            }
        }
    })
    .on_hover_text(name);
    if next != selected.as_deref() {
        *selected = next.map(str::to_owned);
    }
    response
}

fn picker(
    ui: &mut Ui,
    id: &str,
    name: &str,
    width: f32,
    options: impl FnOnce(&mut Ui),
) -> egui::Response {
    ui.allocate_ui_with_layout(
        vec2(width, ui.spacing().interact_size.y),
        Layout::top_down(Align::Min),
        |ui| {
            let response = ComboBox::from_id_salt(id)
                .width(width)
                .truncate()
                .selected_text(name)
                .show_ui(ui, |ui| {
                    ui.set_width(width);
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    options(ui);
                })
                .response;
            // Screen readers: say which filter this is and what it is set to.
            let what = match id {
                "clip-game" => "Game filter",
                "clip-date" => "Date filter",
                other => other,
            };
            let spoken = format!("{what}: {name}");
            response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, spoken.clone()));
            response
        },
    )
    .inner
}

fn label_column(ui: &mut Ui, label: &str) -> egui::Response {
    ui.allocate_ui_with_layout(
        vec2(LABEL_WIDTH, ui.spacing().interact_size.y),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(LABEL_WIDTH);
            ui.label(label)
        },
    )
    .inner
}

fn segments<T: Copy + PartialEq>(ui: &mut Ui, label: &str, current: &mut T, options: &[(&str, T)]) {
    ui.horizontal(|ui| {
        let group = label_column(ui, label);
        let width = widgets::column_width(ui, options.len());
        for &(name, value) in options {
            let selected = value == *current;
            let response = ui
                .add(
                    selectable_button(RichText::new(name).color(TEXT), selected)
                        .min_size(vec2(width, 0.0))
                        .truncate(),
                )
                .labelled_by(group.id);
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::RadioButton,
                    ui.is_enabled(),
                    selected,
                    name,
                )
            });
            if response.clicked() {
                *current = value;
            }
        }
    });
}

fn secondary_button(label: impl Into<egui::WidgetText>, width: f32) -> egui::Button<'static> {
    selectable_button(label, false)
        .fill(INSET)
        .min_size(vec2(width, 0.0))
        .truncate()
}

/// Keyboard users: bring a row into view when Tab lands on one of its controls.
fn follow(response: egui::Response) -> egui::Response {
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
    response
}

fn clip_row(
    ui: &mut Ui,
    clip: &library::Clip,
    texture: Option<&egui::TextureHandle>,
    confirming: bool,
    delete_disabled: bool,
    selection: Option<bool>,
    focus: bool,
) -> bool {
    let duration = clip.seconds.map_or_else(|| "–".to_owned(), clips::fmt_secs);
    let row = card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal(|ui| {
            // The row's full height up front, so the checkbox centres on the thumbnail.
            ui.set_min_height(THUMB_SIZE.y);
            let mut toggled = false;
            if let Some(mut selected) = selection {
                let checkbox = follow(ui.add_enabled(
                    !delete_disabled,
                    egui::Checkbox::without_text(&mut selected),
                ));
                if focus {
                    checkbox.request_focus();
                    checkbox.scroll_to_me(None);
                }
                checkbox.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::Checkbox,
                        !delete_disabled,
                        selected,
                        &clip.name,
                    )
                });
                toggled = checkbox.changed();
            }
            let (rect, _) = ui.allocate_exact_size(THUMB_SIZE, egui::Sense::hover());
            if ui.is_rect_visible(rect) {
                ui.painter().rect_filled(rect, CONTROL_RADIUS, INSET);
                if let Some(texture) = texture {
                    let source = texture.size_vec2();
                    let scale = (rect.width() / source.x).min(rect.height() / source.y);
                    let image_rect = egui::Rect::from_center_size(rect.center(), source * scale);
                    egui::Image::new((texture.id(), image_rect.size()))
                        .corner_radius(CONTROL_RADIUS)
                        .paint_at(ui, image_rect);
                } else {
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        &duration,
                        label_font(14.0),
                        MUTED,
                    );
                }
            }
            let delete = ui
                .vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(
                        egui::Label::new(RichText::new(&clip.name).font(semibold(15.0))).truncate(),
                    )
                    .on_hover_text(&clip.name);
                    let details = format!(
                        "{duration} · {} · {}",
                        file_size(clip.size),
                        relative_date(clip.modified)
                    );
                    let metadata = if clip.game.is_empty() || clip.game == clip.name {
                        details
                    } else {
                        format!("{details} · {}", clip.game)
                    };
                    ui.add(
                        egui::Label::new(numeric_job(ui, &metadata, label_font(12.0), MUTED))
                            .truncate(),
                    )
                    .on_hover_text(metadata);
                    if selection.is_some() {
                        return false;
                    }
                    ui.horizontal(|ui| {
                        let play = follow(ui.add(secondary_button("Play", 44.0)));
                        if focus {
                            play.request_focus();
                            play.scroll_to_me(None);
                        }
                        if play.clicked() {
                            library::play(&clip.path);
                        }
                        if follow(ui.add(secondary_button("Folder", 52.0)))
                            .on_hover_text("Show in folder")
                            .clicked()
                        {
                            library::reveal(&clip.path);
                        }
                        let color = if confirming { ERROR } else { TEXT };
                        let label = if confirming { "Delete?" } else { "Delete" };
                        follow(ui.add_enabled(
                            !delete_disabled,
                            secondary_button(RichText::new(label).color(color), 66.0),
                        ))
                        .on_hover_text(if cfg!(windows) { "Move to the Recycle Bin" } else { "Move to the Trash" })
                        .clicked()
                    })
                    .inner
                })
                .inner;
            toggled || delete
        })
        .inner
    });
    let row_clicked = selection.is_some()
        && !delete_disabled
        && row.response.interact(egui::Sense::CLICK).clicked();
    row.inner || row_clicked
}

fn game_label(game: &str, count: usize) -> String {
    let game = if game.is_empty() {
        "Other files"
    } else {
        game
    };
    format!("{game} ({count})")
}

fn file_size(bytes: u64) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    if mib >= 1024.0 {
        format!("{:.1} GB", mib / 1024.0)
    } else if mib >= 1.0 {
        format!("{mib:.1} MB")
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

fn relative_date(modified: SystemTime) -> String {
    let secs = modified.elapsed().unwrap_or_default().as_secs();
    match secs {
        0..=59 => "Just now".to_owned(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_hold_their_width_at_the_minimum_window_size() {
        let ctx = egui::Context::default();
        super::super::install(&ctx);
        let long_name = "A very long clip filename ".repeat(20);
        let clip = library::Clip {
            path: PathBuf::from(&long_name),
            name: long_name.clone(),
            game: "A long game title ".repeat(20),
            size: 3_000_000_000,
            modified: SystemTime::UNIX_EPOCH,
            seconds: Some(9_999.0),
            file_id: None,
        };
        let device = Device {
            id: "endpoint".to_owned(),
            name: long_name.clone(),
            is_default: true,
            ..Device::default()
        };
        let audio = Snapshot {
            outputs: vec![device.clone()],
            inputs: vec![device],
            apps: vec![audio::App {
                key: r"c:\apps\player.exe".to_owned(),
                name: long_name.clone(),
                has_output: true,
                ..audio::App::default()
            }],
            ..Snapshot::default()
        };
        for (status, mut cfg) in [
            (Status::default(), ClipsConfig::default()),
            (
                Status {
                    running: true,
                    encoder: long_name.clone(),
                    height: 2160,
                    fps: 60.0,
                    recording_since: Some(Instant::now()),
                    saving: 1,
                    hotkeys_ok: true,
                    ..Status::default()
                },
                ClipsConfig {
                    sound: SoundSource::App("player.exe".to_owned()),
                    mic: true,
                    mic_device: Some("endpoint".to_owned()),
                    ..ClipsConfig::default()
                },
            ),
            (
                Status {
                    error: Some(long_name.clone()),
                    ..Status::default()
                },
                ClipsConfig {
                    sound: SoundSource::App("other.exe".to_owned()),
                    game_audio: false,
                    ..ClipsConfig::default()
                },
            ),
        ] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(420.0, 680.0),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().inner_margin(egui::Margin::symmetric(18, 0)))
                    .show(ctx, |ui| {
                        let gutter = ui.spacing().scroll.bar_width;
                        ui.spacing_mut().scroll.floating_allocated_width = 0.0;
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let width = ui.available_width() - gutter;
                                ui.set_width(width);
                                replay_card(ui, &mut cfg, &status);
                                quality_card(ui, &mut cfg, Path::new(&long_name), Some(&audio));
                                let mut panel = ClipsPanel {
                                    game_filter: Some(clip.game.clone()),
                                    selecting: status.running || status.error.is_some(),
                                    selected: [(clip.path.clone(), ident(&clip))].into(),
                                    confirm_selection: status.error.is_some(),
                                    ..Default::default()
                                };
                                panel.replace_entries(vec![clip.clone()]);
                                panel.confirm =
                                    Some((clip.path.clone(), Instant::now() + CONFIRM_TIME, ident(&clip)));
                                panel.show_library(ui);
                                let actual = ui.min_rect().width();
                                assert!(
                                    (actual - width).abs() <= 0.25,
                                    "width {width}, actual {actual}"
                                );
                            });
                    });
            });
        }
    }
}
