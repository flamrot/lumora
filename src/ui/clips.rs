use super::{
    card, label_font, numeric, numeric_job, section_heading, section_strip, selectable_button,
    semibold, widgets, ACCENT, CONTROL_RADIUS, ERROR, INSET, MUTED, TEXT,
};
use crate::clips::{self, library, Status};
use crate::clips_types::{ClipCodec, ClipQuality, ClipResolution, ClipsConfig, ReplayMode};
use crate::config::Config;
use crate::shared::Handle;
use eframe::egui::{self, vec2, Align, Layout, RichText, Ui};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

const SCAN_INTERVAL: Duration = Duration::from_secs(5);
const CONFIRM_TIME: Duration = Duration::from_secs(3);
const ROW_LIMIT: usize = 30;
const THUMB_SIZE: egui::Vec2 = vec2(96.0, 54.0);
const LABEL_WIDTH: f32 = 72.0;
const FOLDER_BUTTON_WIDTH: f32 = 56.0;
const SAVE_KEY: &str = "Ctrl+Shift+F8";
const RECORD_KEY: &str = "Ctrl+Shift+F7";

#[derive(Default)]
pub struct ClipsPanel {
    last_pass: Option<u64>,
    folder: Option<PathBuf>,
    last_scan: Option<(Instant, u64)>,
    entries: Vec<library::Clip>,
    count: usize,
    thumbnails: HashMap<PathBuf, Option<egui::TextureHandle>>,
    worker: Option<LibraryWorker>,
    confirm: Option<(PathBuf, Instant)>,
    deleting: Option<(PathBuf, bool)>,
    library_error: Option<&'static str>,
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
            self.entries.clear();
            self.thumbnails.clear();
            self.count = 0;
            self.library_error = None;
        }
        if opened || folder_changed {
            self.last_scan = None;
            self.confirm = None;
            if self.worker.is_none() {
                self.worker = LibraryWorker::start(ui.ctx().clone()).ok();
                self.library_error = self.worker.is_none().then_some("Couldn’t load clips.");
            }
        }

        let mut settings = cfg.clips.clone();
        replay_card(ui, &mut settings, &status);
        ui.add_space(10.0);
        quality_card(ui, &mut settings, &folder);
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
                self.library_error = Some("Couldn’t load clips.");
                return;
            }
        };
        worker.busy = false;
        match result {
            LibraryResult::Scan(path, entries, count) if path == folder => {
                self.thumbnails.retain(|path, _| {
                    entries.iter().any(|clip| {
                        clip.path == *path
                            && self.entries.iter().any(|old| {
                                old.path == *path
                                    && old.modified == clip.modified
                                    && old.size == clip.size
                            })
                    })
                });
                self.entries = entries;
                self.count = count;
            }
            LibraryResult::Thumbnail(path, image)
                if self.entries.iter().any(|clip| clip.path == path) =>
            {
                let texture = image.map(|image| {
                    ctx.load_texture(path.to_string_lossy(), image, egui::TextureOptions::LINEAR)
                });
                self.thumbnails.insert(path, texture);
            }
            LibraryResult::Delete(deleted) => {
                self.deleting = None;
                self.library_error = (!deleted).then_some("Couldn’t move clip to the Recycle Bin.");
                self.last_scan = None;
            }
            _ => {}
        }
    }

    fn update_library(&mut self, folder: &Path, rev: u64) {
        let Some(worker) = &mut self.worker else {
            return;
        };
        if let Some((path, sent)) = &mut self.deleting {
            if !*sent {
                *sent = worker.request(LibraryJob::Delete(path.clone()));
            }
        } else if self
            .last_scan
            .is_none_or(|(when, previous)| rev != previous || when.elapsed() >= SCAN_INTERVAL)
            && worker.request(LibraryJob::Scan(folder.to_owned()))
        {
            self.last_scan = Some((Instant::now(), rev));
        }
    }

    fn show_library(&mut self, ui: &mut Ui) {
        let count = if self.count > ROW_LIMIT {
            format!("{ROW_LIMIT} of {}", self.count)
        } else {
            self.count.to_string()
        };
        section_strip(ui, "Clips", |ui| {
            ui.label(numeric(count, 12.0).color(MUTED));
        });
        if self.library_error.is_some() || self.entries.is_empty() {
            let (message, color) = if let Some(error) = self.library_error {
                (error, ERROR)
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
        if self.entries.is_empty() {
            return;
        }

        if let Some((_, deadline)) = &self.confirm {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                self.confirm = None;
            } else {
                ui.ctx().request_repaint_after(remaining);
            }
        }
        let mut thumbnail = None;
        let mut delete = None;
        for clip in &self.entries {
            let confirming = self
                .confirm
                .as_ref()
                .is_some_and(|(path, _)| *path == clip.path);
            let cached = self.thumbnails.get(&clip.path);
            let row = ui.push_id(&clip.path, |ui| {
                clip_row(
                    ui,
                    clip,
                    cached.and_then(Option::as_ref),
                    confirming,
                    self.deleting.is_some() || self.worker.is_none(),
                )
            });
            if row.inner {
                delete = Some((&clip.path, confirming));
            }
            if thumbnail.is_none() && cached.is_none() && ui.is_rect_visible(row.response.rect) {
                thumbnail = Some(&clip.path);
            }
        }
        if let Some((path, confirming)) = delete {
            if confirming {
                self.confirm = None;
                self.library_error = None;
                let sent = self
                    .worker
                    .as_mut()
                    .is_some_and(|worker| worker.request(LibraryJob::Delete(path.clone())));
                self.deleting = Some((path.clone(), sent));
            } else {
                self.confirm = Some((path.clone(), Instant::now() + CONFIRM_TIME));
            }
            ui.ctx().request_repaint();
        } else if let (Some(worker), Some(path)) = (&mut self.worker, thumbnail) {
            worker.request(LibraryJob::Thumbnail(path.clone()));
        }
    }
}

enum LibraryJob {
    Scan(PathBuf),
    Thumbnail(PathBuf),
    Delete(PathBuf),
}

enum LibraryResult {
    Scan(PathBuf, Vec<library::Clip>, usize),
    Thumbnail(PathBuf, Option<egui::ColorImage>),
    Delete(bool),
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
                            let mut entries = library::list(&path);
                            let count = entries.len();
                            entries.truncate(ROW_LIMIT);
                            LibraryResult::Scan(path, entries, count)
                        }
                        LibraryJob::Thumbnail(path) => {
                            let image = library::thumbnail(&path, THUMB_SIZE.x as i32).map(
                                |(w, h, rgba)| {
                                    egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba)
                                },
                            );
                            LibraryResult::Thumbnail(path, image)
                        }
                        LibraryJob::Delete(path) => LibraryResult::Delete(library::delete(&path)),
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
                RichText::new("Another app may be using the clip hotkeys.")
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

fn quality_card(ui: &mut Ui, cfg: &mut ClipsConfig, folder: &Path) {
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
        ui.horizontal(|ui| {
            label_column(ui, "Audio");
            ui.checkbox(&mut cfg.game_audio, "PC sound")
                .on_hover_text("Everything you hear, including voice chat");
            ui.checkbox(&mut cfg.mic, "Microphone");
        });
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

fn clip_row(
    ui: &mut Ui,
    clip: &library::Clip,
    texture: Option<&egui::TextureHandle>,
    confirming: bool,
    delete_disabled: bool,
) -> bool {
    let duration = clip.seconds.map_or_else(|| "–".to_owned(), clips::fmt_secs);
    card()
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(THUMB_SIZE, egui::Sense::hover());
                if ui.is_rect_visible(rect) {
                    ui.painter().rect_filled(rect, CONTROL_RADIUS, INSET);
                    if let Some(texture) = texture {
                        let source = texture.size_vec2();
                        let scale = (rect.width() / source.x).min(rect.height() / source.y);
                        let image_rect =
                            egui::Rect::from_center_size(rect.center(), source * scale);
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
                ui.vertical(|ui| {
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
                    ui.horizontal(|ui| {
                        if ui.add(secondary_button("Play", 44.0)).clicked() {
                            library::play(&clip.path);
                        }
                        if ui
                            .add(secondary_button("Folder", 52.0))
                            .on_hover_text("Show in folder")
                            .clicked()
                        {
                            library::reveal(&clip.path);
                        }
                        let color = if confirming { ERROR } else { TEXT };
                        let label = if confirming { "Delete?" } else { "Delete" };
                        ui.add_enabled(
                            !delete_disabled,
                            secondary_button(RichText::new(label).color(color), 66.0),
                        )
                        .on_hover_text("Move to the Recycle Bin")
                        .clicked()
                    })
                    .inner
                })
                .inner
            })
            .inner
        })
        .inner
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
        };
        let mut cfg = ClipsConfig::default();
        for status in [
            Status::default(),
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
            Status {
                error: Some(long_name.clone()),
                ..Status::default()
            },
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
                                quality_card(ui, &mut cfg, Path::new(&long_name));
                                clip_row(ui, &clip, None, status.running, false);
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
