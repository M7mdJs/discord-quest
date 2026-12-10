#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod logic;

use eframe::egui::{self, Color32, RichText, Rounding, Stroke, Vec2};
use logic::{
    detect_discord_token, spawn_enroll_quest, spawn_load_quests, spawn_run_quest, BgEvent,
    QuestItem, QuestStatus,
};
use std::collections::HashMap;
use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    All,
    Accepted,
    Video,
    Available,
    Completed,
}

struct QuestApp {
    token: String,
    show_token: bool,
    tab: Tab,
    search: String,
    quests: Vec<QuestItem>,
    filtered_indices: Vec<usize>,
    logs: Vec<String>,
    last_error: Option<String>,
    running_quest_id: Option<String>,
    stop_flag: Arc<AtomicBool>,
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
    textures: HashMap<String, egui::TextureHandle>,
    initial_load_started: bool,
    visuals_applied: bool,
}

impl QuestApp {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let mut logs = Vec::new();
        let token = env::var("DISCORD_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                let detected = detect_discord_token();
                if detected.is_some() {
                    logs.push("Auto-detected Discord token from local client.".to_string());
                }
                detected
            })
            .unwrap_or_default();

        if token.is_empty() {
            logs.push(
                "Enter your Discord token or click Auto-Detect, then Load Quests.".to_string(),
            );
        }

        Self {
            token,
            show_token: false,
            tab: Tab::All,
            search: String::new(),
            quests: Vec::new(),
            filtered_indices: Vec::new(),
            logs,
            last_error: None,
            running_quest_id: None,
            stop_flag: Arc::new(AtomicBool::new(false)),
            tx,
            rx,
            textures: HashMap::new(),
            initial_load_started: false,
            visuals_applied: false,
        }
    }

    fn push_log(&mut self, msg: String) {
        self.logs.push(msg);
        if self.logs.len() > 200 {
            self.logs.remove(0);
        }
    }

    fn rebuild_filter(&mut self) {
        let query = self.search.trim().to_lowercase();
        self.filtered_indices.clear();
        for (idx, q) in self.quests.iter().enumerate() {
            let tab_match = match self.tab {
                Tab::All => true,
                Tab::Accepted => q.status == QuestStatus::Accepted,
                Tab::Video => q.is_video(),
                Tab::Available => q.status == QuestStatus::Available,
                Tab::Completed => q.status == QuestStatus::Completed,
            };
            let search_match = query.is_empty() || q.name.to_lowercase().contains(&query);
            if tab_match && search_match {
                self.filtered_indices.push(idx);
            }
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let mut filter_dirty = false;
        while let Ok(evt) = self.rx.try_recv() {
            match evt {
                BgEvent::Log(msg) => self.push_log(msg),
                BgEvent::Error(err) => {
                    self.push_log(format!("Error: {err}"));
                    self.last_error = Some(err);
                }
                BgEvent::QuestsLoaded(items) => {
                    self.quests = items;
                    self.last_error = None;
                    filter_dirty = true;
                }
                BgEvent::ImageLoaded(img) => {
                    let color_img = egui::ColorImage::from_rgba_unmultiplied(
                        [img.width, img.height],
                        &img.rgba,
                    );
                    let tex = ctx.load_texture(
                        format!("quest_{}", img.quest_id),
                        color_img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.textures.insert(img.quest_id, tex);
                }
                BgEvent::ProgressUpdated {
                    quest_id,
                    done,
                    completed,
                } => {
                    if let Some(q) = self.quests.iter_mut().find(|item| item.id == quest_id) {
                        q.done = done;
                        if completed {
                            q.status = QuestStatus::Completed;
                            filter_dirty = true;
                        }
                    }
                }
                BgEvent::QuestEnrolled { quest_id } => {
                    if let Some(q) = self.quests.iter_mut().find(|item| item.id == quest_id) {
                        q.status = QuestStatus::Accepted;
                        filter_dirty = true;
                    }
                }
                BgEvent::QuestFinished => {
                    self.running_quest_id = None;
                }
            }
        }
        if filter_dirty {
            self.rebuild_filter();
        }
    }

    fn repaint_notifier(ctx: &egui::Context) -> Arc<dyn Fn() + Send + Sync> {
        let ctx_clone = ctx.clone();
        Arc::new(move || ctx_clone.request_repaint())
    }

    fn trigger_load_quests(&mut self, ctx: &egui::Context) {
        self.last_error = None;
        spawn_load_quests(
            self.token.clone(),
            self.tx.clone(),
            Self::repaint_notifier(ctx),
        );
    }
}

fn apply_discord_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = Color32::from_rgb(24, 25, 29);
    visuals.window_fill = Color32::from_rgb(24, 25, 29);
    visuals.extreme_bg_color = Color32::from_rgb(17, 18, 21);
    visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(35, 37, 42);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(48, 51, 58);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(71, 82, 196);
    visuals.selection.bg_fill = Color32::from_rgb(88, 101, 242);
    ctx.set_visuals(visuals);
}

fn status_badge_color(status: QuestStatus) -> Color32 {
    match status {
        QuestStatus::Accepted => Color32::from_rgb(88, 101, 242),
        QuestStatus::Completed => Color32::from_rgb(35, 165, 90),
        QuestStatus::Expired => Color32::from_rgb(218, 55, 60),
        QuestStatus::Available => Color32::from_rgb(86, 90, 99),
    }
}

impl eframe::App for QuestApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.visuals_applied {
            apply_discord_theme(ctx);
            self.visuals_applied = true;
        }
        if !self.initial_load_started && !self.token.is_empty() {
            self.initial_load_started = true;
            self.trigger_load_quests(ctx);
        }

        self.drain_events(ctx);

        let any_running = self.running_quest_id.is_some();
        let all_count = self.quests.len();
        let acc_count = self
            .quests
            .iter()
            .filter(|q| q.status == QuestStatus::Accepted)
            .count();
        let vid_count = self.quests.iter().filter(|q| q.is_video()).count();
        let avail_count = self
            .quests
            .iter()
            .filter(|q| q.status == QuestStatus::Available)
            .count();
        let comp_count = self
            .quests
            .iter()
            .filter(|q| q.status == QuestStatus::Completed)
            .count();

        egui::TopBottomPanel::top("header_panel")
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(24, 25, 29))
                    .inner_margin(egui::Margin::symmetric(14.0, 10.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(
                        RichText::new("Discord Quest Manager")
                            .size(20.0)
                            .color(Color32::WHITE)
                            .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (label, color) = if any_running {
                            ("Running", Color32::from_rgb(35, 165, 90))
                        } else {
                            ("Idle", Color32::from_rgb(138, 142, 152))
                        };
                        ui.label(RichText::new(label).color(color).strong().small());
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.5, color);
                    });
                });

                ui.add_space(8.0);
                egui::Frame::none()
                    .fill(Color32::from_rgb(35, 37, 42))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 51, 58)))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(10.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Token").color(Color32::from_rgb(181, 186, 193)),
                            );
                            let edit_w = (ui.available_width() - 255.0).max(120.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut self.token)
                                    .password(!self.show_token)
                                    .desired_width(edit_w)
                                    .hint_text("Discord token..."),
                            );
                            if ui
                                .button(if self.show_token { "Hide" } else { "Show" })
                                .clicked()
                            {
                                self.show_token = !self.show_token;
                            }
                            if ui.button("Auto-Detect").clicked() {
                                if let Some(tok) = detect_discord_token() {
                                    self.token = tok;
                                    self.last_error = None;
                                    self.push_log("Auto-detected Discord token.".to_string());
                                    self.trigger_load_quests(ctx);
                                } else {
                                    let msg = "Could not auto-detect token from local Discord app."
                                        .to_string();
                                    self.push_log(msg.clone());
                                    self.last_error = Some(msg);
                                }
                            }
                            let load_btn = egui::Button::new(
                                RichText::new("Load Quests").color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(88, 101, 242));
                            if ui.add(load_btn).clicked() {
                                self.trigger_load_quests(ctx);
                            }
                        });
                    });

                if let Some(err_msg) = self.last_error.clone() {
                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(Color32::from_rgb(78, 30, 34))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(218, 55, 60)))
                        .rounding(Rounding::same(6.0))
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(err_msg)
                                        .color(Color32::from_rgb(255, 205, 208))
                                        .small(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("Dismiss").clicked() {
                                            self.last_error = None;
                                        }
                                    },
                                );
                            });
                        });
                }

                ui.add_space(8.0);
                let prev_tab = self.tab;
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::All, format!("All ({all_count})"));
                    ui.selectable_value(
                        &mut self.tab,
                        Tab::Accepted,
                        format!("Accepted ({acc_count})"),
                    );
                    ui.selectable_value(&mut self.tab, Tab::Video, format!("Video ({vid_count})"));
                    ui.selectable_value(
                        &mut self.tab,
                        Tab::Available,
                        format!("Available ({avail_count})"),
                    );
                    ui.selectable_value(
                        &mut self.tab,
                        Tab::Completed,
                        format!("Completed ({comp_count})"),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.search)
                                .desired_width(140.0)
                                .hint_text("Search quests..."),
                        );
                        if resp.changed() {
                            self.rebuild_filter();
                        }
                    });
                });
                if self.tab != prev_tab {
                    self.rebuild_filter();
                }
            });

        egui::TopBottomPanel::bottom("log_panel")
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(24, 25, 29))
                    .inner_margin(egui::Margin::symmetric(14.0, 10.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Activity Log")
                            .color(Color32::from_rgb(181, 186, 193))
                            .small()
                            .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Clear").clicked() {
                            self.logs.clear();
                        }
                    });
                });
                ui.add_space(4.0);
                egui::Frame::none()
                    .fill(Color32::from_rgb(17, 18, 21))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(42, 44, 50)))
                    .rounding(Rounding::same(8.0))
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        egui::ScrollArea::vertical()
                            .max_height(85.0)
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                for line in &self.logs {
                                    ui.label(
                                        RichText::new(line)
                                            .monospace()
                                            .small()
                                            .color(Color32::from_rgb(181, 186, 193)),
                                    );
                                }
                            });
                    });
            });

        let mut action_run: Option<QuestItem> = None;
        let mut action_stop = false;
        let mut action_enroll: Option<(String, String)> = None;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(Color32::from_rgb(24, 25, 29))
                    .inner_margin(egui::Margin::symmetric(14.0, 4.0)),
            )
            .show(ctx, |ui| {
                if self.filtered_indices.is_empty() {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new("No quests in this category.")
                                .color(Color32::GRAY)
                                .size(14.0),
                        );
                    });
                    return;
                }

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for &idx in &self.filtered_indices {
                            let q = &self.quests[idx];
                            let is_this_running =
                                self.running_quest_id.as_deref() == Some(q.id.as_str());
                            let badge_color = status_badge_color(q.status);
                            let bar_color = if q.status == QuestStatus::Completed {
                                Color32::from_rgb(35, 165, 90)
                            } else {
                                Color32::from_rgb(88, 101, 242)
                            };

                            ui.push_id(&q.id, |ui| {
                                egui::Frame::none()
                                    .fill(Color32::from_rgb(35, 37, 42))
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        if is_this_running {
                                            Color32::from_rgb(35, 165, 90)
                                        } else {
                                            Color32::from_rgb(50, 53, 60)
                                        },
                                    ))
                                    .rounding(Rounding::same(10.0))
                                    .inner_margin(10.0)
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            if let Some(tex) = self.textures.get(&q.id) {
                                                ui.add(
                                                    egui::Image::new(tex)
                                                        .fit_to_exact_size(Vec2::new(56.0, 56.0))
                                                        .rounding(Rounding::same(8.0)),
                                                );
                                            } else {
                                                let (rect, _) = ui.allocate_exact_size(
                                                    Vec2::new(56.0, 56.0),
                                                    egui::Sense::hover(),
                                                );
                                                ui.painter().rect_filled(
                                                    rect,
                                                    Rounding::same(8.0),
                                                    Color32::from_rgb(48, 51, 58),
                                                );
                                                let initial = q
                                                    .name
                                                    .chars()
                                                    .next()
                                                    .unwrap_or('Q')
                                                    .to_string();
                                                ui.painter().text(
                                                    rect.center(),
                                                    egui::Align2::CENTER_CENTER,
                                                    initial,
                                                    egui::FontId::proportional(22.0),
                                                    Color32::from_rgb(181, 186, 193),
                                                );
                                            }

                                            ui.add_space(8.0);
                                            ui.vertical(|ui| {
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(&q.name)
                                                            .size(15.0)
                                                            .color(Color32::WHITE)
                                                            .strong(),
                                                    );
                                                    ui.label(
                                                        RichText::new(format!(
                                                            " {} ",
                                                            q.status.label()
                                                        ))
                                                        .background_color(badge_color)
                                                        .color(Color32::WHITE)
                                                        .small(),
                                                    );
                                                    if let Some(reward) = &q.reward_label {
                                                        ui.label(
                                                            RichText::new(reward)
                                                                .color(Color32::from_rgb(
                                                                    240, 178, 50,
                                                                ))
                                                                .small(),
                                                        );
                                                    }
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new(&q.task)
                                                                    .color(Color32::from_rgb(
                                                                        148, 155, 164,
                                                                    ))
                                                                    .small(),
                                                            );
                                                        },
                                                    );
                                                });

                                                ui.add_space(6.0);
                                                if q.needed > 0 {
                                                    let frac = (q.done as f32 / q.needed as f32)
                                                        .clamp(0.0, 1.0);
                                                    let pct = (frac * 100.0) as i32;
                                                    ui.add(
                                                        egui::ProgressBar::new(frac)
                                                            .fill(bar_color)
                                                            .desired_height(18.0)
                                                            .text(format!(
                                                                "{}/{}s ({pct}%)",
                                                                q.done, q.needed
                                                            )),
                                                    );
                                                }

                                                if q.is_runnable() {
                                                    ui.add_space(6.0);
                                                    ui.horizontal(|ui| {
                                                        if is_this_running {
                                                            let stop_btn = egui::Button::new(
                                                                RichText::new("Stop Quest")
                                                                    .color(Color32::WHITE),
                                                            )
                                                            .fill(Color32::from_rgb(218, 55, 60))
                                                            .min_size(Vec2::new(104.0, 26.0));
                                                            if ui.add(stop_btn).clicked() {
                                                                action_stop = true;
                                                            }
                                                        } else {
                                                            let run_btn = egui::Button::new(
                                                                RichText::new("Run Quest")
                                                                    .color(Color32::WHITE),
                                                            )
                                                            .fill(Color32::from_rgb(35, 165, 90))
                                                            .min_size(Vec2::new(104.0, 26.0));
                                                            if ui
                                                                .add_enabled(!any_running, run_btn)
                                                                .clicked()
                                                            {
                                                                action_run = Some(q.clone());
                                                            }
                                                        }
                                                    });
                                                } else if q.status == QuestStatus::Available {
                                                    ui.add_space(6.0);
                                                    let accept_btn = egui::Button::new(
                                                        RichText::new("Accept Quest")
                                                            .color(Color32::WHITE),
                                                    )
                                                    .fill(Color32::from_rgb(88, 101, 242))
                                                    .min_size(Vec2::new(104.0, 26.0));
                                                    if ui.add(accept_btn).clicked() {
                                                        action_enroll =
                                                            Some((q.id.clone(), q.name.clone()));
                                                    }
                                                }
                                            });
                                        });
                                    });
                            });
                            ui.add_space(6.0);
                        }
                    });
            });

        if action_stop {
            self.stop_flag.store(true, Ordering::Relaxed);
        }
        if let Some(q) = action_run {
            self.running_quest_id = Some(q.id.clone());
            spawn_run_quest(
                self.token.clone(),
                q,
                self.stop_flag.clone(),
                self.tx.clone(),
                Self::repaint_notifier(ctx),
            );
        }
        if let Some((qid, qname)) = action_enroll {
            spawn_enroll_quest(
                self.token.clone(),
                qid,
                qname,
                self.tx.clone(),
                Self::repaint_notifier(ctx),
            );
        }
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([720.0, 660.0])
            .with_min_inner_size([580.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Discord Quest Manager",
        options,
        Box::new(|_cc| Ok(Box::new(QuestApp::new()))),
    )
}
