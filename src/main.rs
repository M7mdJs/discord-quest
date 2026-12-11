#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod logic;

use eframe::egui::{self, Align, Color32, FontId, Layout, RichText, Rounding, Stroke, Vec2};
use logic::{
    detect_discord_token, filter_and_sort_indices, spawn_enroll_quest, spawn_load_quests,
    spawn_run_quest, BgEvent, QuestItem, QuestKind, QuestStatus, SortMode, Tab, TypeFilter,
};
use std::collections::HashMap;
use std::env;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

const BG: Color32 = Color32::from_rgb(15, 16, 21);
const BG_DEEP: Color32 = Color32::from_rgb(10, 11, 15);
const SURFACE: Color32 = Color32::from_rgb(24, 26, 34);
const SURFACE_HI: Color32 = Color32::from_rgb(33, 36, 48);
const BORDER: Color32 = Color32::from_rgb(42, 46, 60);
const TEXT: Color32 = Color32::from_rgb(236, 239, 246);
const TEXT_DIM: Color32 = Color32::from_rgb(148, 156, 175);
const TEXT_FAINT: Color32 = Color32::from_rgb(104, 112, 130);
const ACCENT: Color32 = Color32::from_rgb(88, 101, 242);
const ACCENT_HI: Color32 = Color32::from_rgb(120, 131, 255);
const GREEN: Color32 = Color32::from_rgb(35, 165, 90);
const RED: Color32 = Color32::from_rgb(237, 66, 69);
const AMBER: Color32 = Color32::from_rgb(250, 166, 26);
const SKY: Color32 = Color32::from_rgb(14, 165, 233);
const VIOLET: Color32 = Color32::from_rgb(155, 110, 255);
const ORANGE: Color32 = Color32::from_rgb(249, 115, 22);
const TEAL: Color32 = Color32::from_rgb(20, 184, 166);
const SLATE: Color32 = Color32::from_rgb(100, 116, 139);

const THUMB_SIZE: f32 = 72.0;
const ACTION_BTN_W: f32 = 124.0;
const MAX_LOG_LINES: usize = 200;

struct QuestApp {
    token: String,
    show_token: bool,
    tab: Tab,
    type_filter: TypeFilter,
    sort_mode: SortMode,
    video_speed: u32,
    search: String,
    quests: Vec<QuestItem>,
    filtered_indices: Vec<usize>,
    logs: Vec<String>,
    log_open: bool,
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
            type_filter: TypeFilter::All,
            sort_mode: SortMode::ActiveFirst,
            video_speed: 3,
            search: String::new(),
            quests: Vec::new(),
            filtered_indices: Vec::new(),
            logs,
            log_open: true,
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
        if self.logs.len() > MAX_LOG_LINES {
            self.logs.remove(0);
        }
    }

    fn rebuild_filter(&mut self) {
        self.filtered_indices = filter_and_sort_indices(
            &self.quests,
            self.tab,
            self.type_filter,
            self.sort_mode,
            &self.search,
        );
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

fn with_alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

fn fmt_secs(total: i64) -> String {
    let s = total.max(0);
    let (h, m, sec) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {sec:02}s")
    } else {
        format!("{sec}s")
    }
}

fn log_color(line: &str) -> Color32 {
    let lower = line.to_lowercase();
    if lower.starts_with("error") || lower.contains("failed") {
        Color32::from_rgb(252, 165, 165)
    } else if lower.contains("completed")
        || lower.contains("enrolled")
        || lower.contains("auto-detected")
    {
        Color32::from_rgb(134, 239, 172)
    } else {
        TEXT_DIM
    }
}

fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.spacing.interact_size.y = 30.0;
    style.spacing.scroll.bar_width = 8.0;
    style.text_styles.insert(
        egui::TextStyle::Heading,
        FontId::new(22.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Body,
        FontId::new(14.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        FontId::new(13.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        FontId::new(11.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        FontId::new(12.5, egui::FontFamily::Monospace),
    );

    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.extreme_bg_color = BG_DEEP;
    v.faint_bg_color = SURFACE;
    v.window_stroke = Stroke::new(1.0_f32, BORDER);
    v.window_rounding = Rounding::same(12.0);
    v.menu_rounding = Rounding::same(8.0);
    v.selection.bg_fill = with_alpha(ACCENT, 140);
    v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);

    let radius = Rounding::same(8.0);
    v.widgets.noninteractive.bg_fill = SURFACE;
    v.widgets.noninteractive.weak_bg_fill = SURFACE;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.noninteractive.rounding = radius;

    v.widgets.inactive.bg_fill = SURFACE_HI;
    v.widgets.inactive.weak_bg_fill = SURFACE_HI;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT);
    v.widgets.inactive.rounding = radius;

    v.widgets.hovered.bg_fill = Color32::from_rgb(48, 53, 74);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(48, 53, 74);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, with_alpha(ACCENT_HI, 200));
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.hovered.rounding = radius;
    v.widgets.hovered.expansion = 0.0;

    v.widgets.active.bg_fill = ACCENT;
    v.widgets.active.weak_bg_fill = ACCENT;
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_HI);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    v.widgets.active.rounding = radius;
    v.widgets.active.expansion = 0.0;

    v.widgets.open.bg_fill = SURFACE_HI;
    v.widgets.open.weak_bg_fill = SURFACE_HI;
    v.widgets.open.rounding = radius;

    style.visuals = v;
    ctx.set_style(style);
}

fn status_accent(status: QuestStatus) -> Color32 {
    match status {
        QuestStatus::Accepted => ACCENT,
        QuestStatus::Completed => GREEN,
        QuestStatus::Expired => RED,
        QuestStatus::Available => TEXT_FAINT,
    }
}

fn kind_badge_color(kind: QuestKind) -> Color32 {
    match kind {
        QuestKind::Video => SKY,
        QuestKind::Game => VIOLET,
        QuestKind::Stream => ORANGE,
        QuestKind::Activity => TEAL,
        QuestKind::Other => SLATE,
    }
}

fn pill(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::none()
        .fill(bg)
        .rounding(Rounding::same(99.0))
        .inner_margin(egui::Margin::symmetric(9.0, 2.0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(10.5).color(fg).strong());
        });
}

fn chip_button(ui: &mut egui::Ui, selected: bool, text: &str, compact: bool) -> egui::Response {
    let (fill, fg, stroke) = if selected {
        (ACCENT, Color32::WHITE, Stroke::new(1.0_f32, ACCENT_HI))
    } else {
        (SURFACE, TEXT_DIM, Stroke::new(1.0_f32, BORDER))
    };
    let height = if compact { 24.0 } else { 32.0 };
    let size = if compact { 12.5 } else { 13.5 };
    ui.add(
        egui::Button::new(RichText::new(text).size(size).color(fg).strong())
            .fill(fill)
            .stroke(stroke)
            .rounding(Rounding::same(if compact { 6.0 } else { 9.0 }))
            .min_size(Vec2::new(0.0, height)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn action_button(ui: &mut egui::Ui, text: &str, fill: Color32, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(Color32::WHITE).strong())
            .fill(fill)
            .rounding(Rounding::same(9.0))
            .min_size(Vec2::new(ACTION_BTN_W, 34.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn progress_bar(ui: &mut egui::Ui, frac: f32, color: Color32, label: &str) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 16.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(8.0), BG_DEEP);
    painter.rect_stroke(rect, Rounding::same(8.0), Stroke::new(1.0_f32, BORDER));
    let frac = frac.clamp(0.0, 1.0);
    if frac > 0.0 {
        let min_w = 16.0_f32.min(rect.width());
        let fill_w = (rect.width() * frac).clamp(min_w, rect.width());
        let fill = egui::Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        painter.rect_filled(fill, Rounding::same(8.0), color);
    }
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.5),
        Color32::WHITE,
    );
}

fn thumbnail(ui: &mut egui::Ui, tex: Option<&egui::TextureHandle>, name: &str, tint: Color32) {
    let size = Vec2::splat(THUMB_SIZE);
    if let Some(tex) = tex {
        ui.add(
            egui::Image::new(tex)
                .fit_to_exact_size(size)
                .rounding(Rounding::same(12.0)),
        );
    } else {
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, Rounding::same(12.0), with_alpha(tint, 45));
        painter.rect_stroke(
            rect,
            Rounding::same(12.0),
            Stroke::new(1.0_f32, with_alpha(tint, 90)),
        );
        let initial = name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "Q".to_string());
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            initial,
            FontId::proportional(28.0),
            tint,
        );
    }
}

enum CardAction {
    Run,
    Stop,
    Enroll,
}

fn quest_card(
    ui: &mut egui::Ui,
    q: &QuestItem,
    tex: Option<&egui::TextureHandle>,
    is_running: bool,
    any_running: bool,
    speed: u32,
) -> Option<CardAction> {
    let kind = q.kind();
    let kind_color = kind_badge_color(kind);
    let accent = if is_running {
        GREEN
    } else {
        status_accent(q.status)
    };
    let bar_color = if q.status == QuestStatus::Completed {
        GREEN
    } else if kind == QuestKind::Video {
        SKY
    } else {
        ACCENT
    };
    let mut action = None;

    let card = egui::Frame::none()
        .fill(SURFACE)
        .stroke(Stroke::new(
            1.0_f32,
            if is_running {
                with_alpha(GREEN, 170)
            } else {
                BORDER
            },
        ))
        .rounding(Rounding::same(14.0))
        .inner_margin(egui::Margin {
            left: 20.0,
            right: 14.0,
            top: 12.0,
            bottom: 12.0,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                thumbnail(ui, tex, &q.name, kind_color);
                ui.add_space(4.0);

                let mid_w = (ui.available_width() - ACTION_BTN_W - 14.0).max(160.0);
                ui.vertical(|ui| {
                    ui.set_width(mid_w);
                    ui.spacing_mut().item_spacing.y = 6.0;
                    ui.add(
                        egui::Label::new(RichText::new(&q.name).size(15.5).color(TEXT).strong())
                            .truncate(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        pill(ui, kind.label(), kind_color, with_alpha(kind_color, 36));
                        let status_label = if is_running {
                            "RUNNING"
                        } else {
                            q.status.label()
                        };
                        let status_color = status_accent(q.status);
                        pill(
                            ui,
                            &status_label.to_uppercase(),
                            if is_running { GREEN } else { status_color },
                            with_alpha(if is_running { GREEN } else { status_color }, 36),
                        );
                        if let Some(reward) = &q.reward_label {
                            pill(ui, reward, AMBER, with_alpha(AMBER, 34));
                        }
                    });
                    if q.needed > 0 {
                        let frac = q.progress_ratio();
                        let pct = (frac * 100.0).round() as i32;
                        progress_bar(ui, frac, bar_color, &format!("{pct}%"));
                        let left = q.needed - q.done;
                        let detail = if left > 0 {
                            format!(
                                "{} of {}  ·  {} left",
                                fmt_secs(q.done),
                                fmt_secs(q.needed),
                                fmt_secs(left)
                            )
                        } else {
                            format!("{} of {}", fmt_secs(q.needed), fmt_secs(q.needed))
                        };
                        ui.label(RichText::new(detail).small().color(TEXT_DIM));
                    }
                });

                ui.vertical(|ui| {
                    ui.set_width(ACTION_BTN_W);
                    ui.add_space(((THUMB_SIZE - 34.0) / 2.0).max(0.0));
                    if q.is_runnable() {
                        if is_running {
                            if action_button(ui, "Stop Quest", RED, true).clicked() {
                                action = Some(CardAction::Stop);
                            }
                        } else {
                            let label = if q.is_video() {
                                format!("Run  ({speed}x)")
                            } else {
                                "Run Quest".to_string()
                            };
                            if action_button(ui, &label, GREEN, !any_running).clicked() {
                                action = Some(CardAction::Run);
                            }
                        }
                    } else if q.status == QuestStatus::Available
                        && action_button(ui, "Accept Quest", ACCENT, true).clicked()
                    {
                        action = Some(CardAction::Enroll);
                    }
                });
            });
        });

    let rect = card.response.rect;
    let painter = ui.painter();
    painter.rect_filled(
        egui::Rect::from_min_size(
            rect.min + Vec2::new(8.0, 14.0),
            Vec2::new(4.0, (rect.height() - 28.0).max(4.0)),
        ),
        Rounding::same(2.0),
        accent,
    );
    if card.response.hovered() {
        painter.rect_stroke(
            rect,
            Rounding::same(14.0),
            Stroke::new(1.0_f32, with_alpha(ACCENT_HI, 120)),
        );
    }
    action
}

impl eframe::App for QuestApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.visuals_applied {
            apply_theme(ctx);
            self.visuals_applied = true;
        }
        if !self.initial_load_started && !self.token.is_empty() {
            self.initial_load_started = true;
            self.trigger_load_quests(ctx);
        }

        self.drain_events(ctx);

        let any_running = self.running_quest_id.is_some();
        if any_running {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
        let running_name: Option<String> = self.running_quest_id.as_ref().and_then(|id| {
            self.quests
                .iter()
                .find(|q| &q.id == id)
                .map(|q| q.name.clone())
        });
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

        let prev_tab = self.tab;
        let prev_type = self.type_filter;
        let prev_sort = self.sort_mode;
        let mut search_changed = false;

        egui::TopBottomPanel::top("header_panel")
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(18.0, 14.0)),
            )
            .show(ctx, |ui| {
                // Brand row + live status
                ui.horizontal(|ui| {
                    let (logo, _) = ui.allocate_exact_size(Vec2::splat(38.0), egui::Sense::hover());
                    ui.painter().rect_filled(logo, Rounding::same(11.0), ACCENT);
                    ui.painter().rect_stroke(
                        logo,
                        Rounding::same(11.0),
                        Stroke::new(1.0_f32, ACCENT_HI),
                    );
                    ui.painter().text(
                        logo.center(),
                        egui::Align2::CENTER_CENTER,
                        "Q",
                        FontId::proportional(21.0),
                        Color32::WHITE,
                    );
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.horizontal(|ui| {
                            ui.heading(RichText::new("Quest Manager").color(TEXT).strong());
                            pill(
                                ui,
                                &format!("v{}", env!("CARGO_PKG_VERSION")),
                                ACCENT_HI,
                                with_alpha(ACCENT, 40),
                            );
                        });
                        ui.label(
                            RichText::new("Discord Quests for Phoenix & Desktop")
                                .small()
                                .color(TEXT_FAINT),
                        );
                    });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (label, color) = if any_running {
                            ("Running", GREEN)
                        } else {
                            ("Idle", TEXT_DIM)
                        };
                        egui::Frame::none()
                            .fill(with_alpha(color, 28))
                            .stroke(Stroke::new(1.0_f32, with_alpha(color, 90)))
                            .rounding(Rounding::same(99.0))
                            .inner_margin(egui::Margin::symmetric(12.0, 5.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 7.0;
                                    let pulse = if any_running {
                                        let t = ui.ctx().input(|i| i.time) as f32;
                                        0.55 + 0.45 * (t * 4.0).sin().abs()
                                    } else {
                                        1.0
                                    };
                                    let (dot, _) = ui.allocate_exact_size(
                                        Vec2::splat(10.0),
                                        egui::Sense::hover(),
                                    );
                                    ui.painter().circle_filled(
                                        dot.center(),
                                        4.5,
                                        color.gamma_multiply(pulse),
                                    );
                                    let text = match &running_name {
                                        Some(name) => format!("Running: {name}"),
                                        None => label.to_string(),
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(text).color(color).strong().small(),
                                        )
                                        .truncate(),
                                    );
                                });
                            });
                    });
                });

                ui.add_space(10.0);

                // Token card
                egui::Frame::none()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .rounding(Rounding::same(12.0))
                    .inner_margin(egui::Margin::symmetric(12.0, 10.0))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let load_btn = egui::Button::new(
                                    RichText::new("Load Quests").color(Color32::WHITE).strong(),
                                )
                                .fill(ACCENT)
                                .rounding(Rounding::same(8.0))
                                .min_size(Vec2::new(0.0, 32.0));
                                if ui
                                    .add(load_btn)
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    self.trigger_load_quests(ctx);
                                }
                                if ui
                                    .add(
                                        egui::Button::new("Auto-Detect")
                                            .min_size(Vec2::new(0.0, 32.0)),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    if let Some(tok) = detect_discord_token() {
                                        self.token = tok;
                                        self.last_error = None;
                                        self.push_log("Auto-detected Discord token.".to_string());
                                        self.trigger_load_quests(ctx);
                                    } else {
                                        let msg =
                                            "Could not auto-detect token from local Discord app."
                                                .to_string();
                                        self.push_log(msg.clone());
                                        self.last_error = Some(msg);
                                    }
                                }
                                if ui
                                    .add(
                                        egui::Button::new(if self.show_token {
                                            "Hide"
                                        } else {
                                            "Show"
                                        })
                                        .min_size(Vec2::new(0.0, 32.0)),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    self.show_token = !self.show_token;
                                }
                                let edit_w = ui.available_width().max(100.0);
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.token)
                                        .password(!self.show_token)
                                        .desired_width(edit_w)
                                        .margin(egui::Margin::symmetric(10.0, 7.0))
                                        .hint_text("Discord token…"),
                                );
                            });
                        });
                    });

                if let Some(err_msg) = self.last_error.clone() {
                    ui.add_space(2.0);
                    egui::Frame::none()
                        .fill(with_alpha(RED, 30))
                        .stroke(Stroke::new(1.0_f32, with_alpha(RED, 140)))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(err_msg)
                                        .color(Color32::from_rgb(254, 202, 202))
                                        .small(),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("Dismiss").clicked() {
                                        self.last_error = None;
                                    }
                                });
                            });
                        });
                }

                ui.add_space(4.0);

                // Tabs + search
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (tab, label, count) in [
                        (Tab::All, "All", all_count),
                        (Tab::Accepted, "Accepted", acc_count),
                        (Tab::Video, "Video", vid_count),
                        (Tab::Available, "Available", avail_count),
                        (Tab::Completed, "Completed", comp_count),
                    ] {
                        if chip_button(ui, self.tab == tab, &format!("{label}  {count}"), false)
                            .clicked()
                        {
                            self.tab = tab;
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.search)
                                .desired_width(170.0)
                                .margin(egui::Margin::symmetric(10.0, 6.0))
                                .hint_text("Search quests…"),
                        );
                        if resp.changed() {
                            search_changed = true;
                        }
                    });
                });

                // Filters + speed
                ui.horizontal(|ui| {
                    ui.label(RichText::new("TYPE").size(10.5).color(TEXT_FAINT).strong());
                    egui::ComboBox::from_id_salt("type_filter_combo")
                        .selected_text(self.type_filter.label())
                        .width(110.0)
                        .show_ui(ui, |ui| {
                            for tf in [TypeFilter::All, TypeFilter::Video, TypeFilter::Game] {
                                ui.selectable_value(&mut self.type_filter, tf, tf.label());
                            }
                        });

                    ui.add_space(8.0);
                    ui.label(RichText::new("SORT").size(10.5).color(TEXT_FAINT).strong());
                    egui::ComboBox::from_id_salt("sort_mode_combo")
                        .selected_text(self.sort_mode.label())
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            for sm in [
                                SortMode::ActiveFirst,
                                SortMode::ProgressDesc,
                                SortMode::ShortestFirst,
                                SortMode::NameAsc,
                            ] {
                                ui.selectable_value(&mut self.sort_mode, sm, sm.label());
                            }
                        });

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for spd in [5_u32, 4, 3, 2, 1] {
                            if chip_button(ui, self.video_speed == spd, &format!("{spd}x"), true)
                                .clicked()
                            {
                                self.video_speed = spd;
                            }
                        }
                        ui.add_space(4.0);
                        ui.label(RichText::new("VIDEO SPEED").size(10.5).color(SKY).strong());
                    });
                });
            });

        if self.tab != prev_tab
            || self.type_filter != prev_type
            || self.sort_mode != prev_sort
            || search_changed
        {
            self.rebuild_filter();
        }

        egui::TopBottomPanel::bottom("log_panel")
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(18.0, 10.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("ACTIVITY LOG")
                            .size(10.5)
                            .color(TEXT_FAINT)
                            .strong(),
                    );
                    pill(
                        ui,
                        &self.logs.len().to_string(),
                        TEXT_DIM,
                        with_alpha(TEXT_DIM, 30),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .small_button(if self.log_open { "Collapse" } else { "Expand" })
                            .clicked()
                        {
                            self.log_open = !self.log_open;
                        }
                        if ui.small_button("Clear").clicked() {
                            self.logs.clear();
                        }
                    });
                });
                if self.log_open {
                    egui::Frame::none()
                        .fill(BG_DEEP)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(egui::Margin::symmetric(10.0, 8.0))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 2.0;
                            egui::ScrollArea::vertical()
                                .max_height(88.0)
                                .auto_shrink([false, false])
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    if self.logs.is_empty() {
                                        ui.label(
                                            RichText::new("Nothing logged yet.")
                                                .small()
                                                .color(TEXT_FAINT),
                                        );
                                    }
                                    for line in &self.logs {
                                        ui.label(
                                            RichText::new(line)
                                                .monospace()
                                                .small()
                                                .color(log_color(line)),
                                        );
                                    }
                                });
                        });
                }
            });

        let mut action_run: Option<QuestItem> = None;
        let mut action_stop = false;
        let mut action_enroll: Option<(String, String)> = None;
        let mut action_reset = false;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(18.0, 4.0)),
            )
            .show(ctx, |ui| {
                if self.filtered_indices.is_empty() {
                    ui.add_space(48.0);
                    ui.vertical_centered(|ui| {
                        let (title, hint) = if self.token.trim().is_empty() {
                            (
                                "Connect your account",
                                "Paste a token above or press Auto-Detect to get started.",
                            )
                        } else if self.quests.is_empty() {
                            (
                                "No quests loaded yet",
                                "Press Load Quests to fetch what's available on your account.",
                            )
                        } else {
                            (
                                "No quests match these filters",
                                "Try a different tab, type or search term.",
                            )
                        };
                        let (icon, _) =
                            ui.allocate_exact_size(Vec2::splat(56.0), egui::Sense::hover());
                        ui.painter()
                            .circle_filled(icon.center(), 28.0, with_alpha(ACCENT, 30));
                        ui.painter().circle_stroke(
                            icon.center(),
                            28.0,
                            Stroke::new(1.0_f32, with_alpha(ACCENT_HI, 90)),
                        );
                        ui.painter().text(
                            icon.center(),
                            egui::Align2::CENTER_CENTER,
                            "?",
                            FontId::proportional(24.0),
                            ACCENT_HI,
                        );
                        ui.add_space(6.0);
                        ui.label(RichText::new(title).size(16.0).color(TEXT).strong());
                        ui.label(RichText::new(hint).color(TEXT_DIM));
                        if !self.quests.is_empty()
                            && ui
                                .add(egui::Button::new("Reset filters"))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                        {
                            action_reset = true;
                        }
                    });
                    return;
                }

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        for &idx in &self.filtered_indices {
                            let q = &self.quests[idx];
                            let is_this_running =
                                self.running_quest_id.as_deref() == Some(q.id.as_str());
                            let picked = ui
                                .push_id(&q.id, |ui| {
                                    quest_card(
                                        ui,
                                        q,
                                        self.textures.get(&q.id),
                                        is_this_running,
                                        any_running,
                                        self.video_speed,
                                    )
                                })
                                .inner;
                            match picked {
                                Some(CardAction::Run) => action_run = Some(q.clone()),
                                Some(CardAction::Stop) => action_stop = true,
                                Some(CardAction::Enroll) => {
                                    action_enroll = Some((q.id.clone(), q.name.clone()));
                                }
                                None => {}
                            }
                            ui.add_space(4.0);
                        }
                    });
            });

        if action_reset {
            self.tab = Tab::All;
            self.type_filter = TypeFilter::All;
            self.search.clear();
            self.rebuild_filter();
        }
        if action_stop {
            self.stop_flag.store(true, Ordering::Relaxed);
        }
        if let Some(q) = action_run {
            self.running_quest_id = Some(q.id.clone());
            spawn_run_quest(
                self.token.clone(),
                q,
                self.video_speed,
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
            .with_inner_size([820.0, 740.0])
            .with_min_inner_size([640.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Discord Quest Manager",
        options,
        Box::new(|_cc| Ok(Box::new(QuestApp::new()))),
    )
}

#[cfg(test)]
mod tests {
    use super::fmt_secs;

    #[test]
    fn fmt_secs_formats_each_range() {
        assert_eq!(fmt_secs(-5), "0s");
        assert_eq!(fmt_secs(0), "0s");
        assert_eq!(fmt_secs(59), "59s");
        assert_eq!(fmt_secs(60), "1m 00s");
        assert_eq!(fmt_secs(125), "2m 05s");
        assert_eq!(fmt_secs(3600), "1h 00m");
        assert_eq!(fmt_secs(3725), "1h 02m");
    }
}
