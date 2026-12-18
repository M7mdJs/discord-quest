#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod logic;

use eframe::egui::{self, Align, Color32, FontId, Layout, RichText, Rounding, Stroke, Vec2};
use logic::{
    compute_tab_counts, detect_all_discord_tokens, filter_and_sort_indices, spawn_claim_reward,
    spawn_enroll_quest, spawn_load_quests, spawn_run_queue, BgEvent, DetectedToken, LoadQuestsJob,
    NetworkConfig, QuestItem, QuestKind, QuestStatus, RunQueueJob, SortMode, Tab, TabCounts,
    TypeFilter, LOCALES,
};
use std::collections::{HashMap, HashSet};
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
const SKY: Color32 = Color32::from_rgb(14, 165, 233);
const VIOLET: Color32 = Color32::from_rgb(155, 110, 255);
const ORANGE: Color32 = Color32::from_rgb(249, 115, 22);
const TEAL: Color32 = Color32::from_rgb(20, 184, 166);
const SLATE: Color32 = Color32::from_rgb(100, 116, 139);

const CARD_BG: Color32 = Color32::from_rgb(18, 19, 25);
const CARD_MIN_W: f32 = 360.0;
const CARD_GAP: f32 = 14.0;
const BANNER_H: f32 = 128.0;
const BODY_MIN_H: f32 = 200.0;
const MAX_LOG_LINES: usize = 200;

struct QuestApp {
    token: String,
    loaded_token: String,
    detected_tokens: Vec<DetectedToken>,
    show_token: bool,
    net: NetworkConfig,
    show_network: bool,
    tab: Tab,
    type_filter: TypeFilter,
    sort_mode: SortMode,
    hide_expired: bool,
    video_speed: u32,
    search: String,
    quests: Vec<QuestItem>,
    filtered_indices: Vec<usize>,
    tab_counts: TabCounts,
    pending_quests: HashSet<String>,
    logs: Vec<String>,
    log_open: bool,
    synced_at: Option<String>,
    last_error: Option<String>,
    load_id: u64,
    is_loading: bool,
    run_id: u64,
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
        let detected_tokens = detect_all_discord_tokens();
        let token = env::var("DISCORD_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                if let Some(first) = detected_tokens.first() {
                    logs.push(format!(
                        "Auto-detected {} token ({} account(s) found).",
                        first.label,
                        detected_tokens.len()
                    ));
                    Some(first.token.clone())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        if token.is_empty() {
            logs.push(
                "Enter your Discord token or click Auto-Detect, then Load Quests.".to_string(),
            );
        }

        Self {
            loaded_token: token.trim().to_string(),
            token,
            detected_tokens,
            show_token: false,
            net: NetworkConfig::default(),
            show_network: false,
            tab: Tab::All,
            type_filter: TypeFilter::All,
            sort_mode: SortMode::ActiveFirst,
            hide_expired: true,
            video_speed: 3,
            search: String::new(),
            quests: Vec::new(),
            filtered_indices: Vec::new(),
            tab_counts: TabCounts::default(),
            pending_quests: HashSet::new(),
            logs,
            log_open: true,
            synced_at: None,
            last_error: None,
            load_id: 0,
            is_loading: false,
            run_id: 0,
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
        self.tab_counts = compute_tab_counts(&self.quests, self.hide_expired);
        self.filtered_indices = filter_and_sort_indices(
            &self.quests,
            self.tab,
            self.type_filter,
            self.sort_mode,
            self.hide_expired,
            &self.search,
        );
    }

    fn stop_active_run(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        self.run_id = self.run_id.wrapping_add(1);
        self.running_quest_id = None;
    }

    fn start_queue(&mut self, ctx: &egui::Context, queue: Vec<QuestItem>) {
        let Some(first) = queue.first() else {
            return;
        };
        self.stop_flag.store(true, Ordering::Relaxed);
        self.run_id = self.run_id.wrapping_add(1);
        let new_flag = Arc::new(AtomicBool::new(false));
        self.stop_flag = Arc::clone(&new_flag);
        self.running_quest_id = Some(first.id.clone());
        spawn_run_queue(
            RunQueueJob {
                run_id: self.run_id,
                token: self.token.clone(),
                net: self.net.clone(),
                quests: queue,
                video_speed: self.video_speed,
                stop_flag: new_flag,
            },
            self.tx.clone(),
            Self::repaint_notifier(ctx),
        );
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let mut filter_dirty = false;
        let mut should_refresh = false;
        while let Ok(evt) = self.rx.try_recv() {
            match evt {
                BgEvent::Log(msg) => self.push_log(msg),
                BgEvent::Error(err) => {
                    self.push_log(format!("Error: {err}"));
                    self.last_error = Some(err);
                }
                BgEvent::QuestsLoaded { load_id, items } => {
                    if load_id == self.load_id {
                        self.is_loading = false;
                        self.quests = items;
                        self.synced_at = Some(chrono::Local::now().format("%H:%M:%S").to_string());
                        self.last_error = None;
                        filter_dirty = true;
                    }
                }
                BgEvent::LoadFailed { load_id, error } => {
                    if load_id == self.load_id {
                        self.is_loading = false;
                        self.push_log(format!("Error: {error}"));
                        self.last_error = Some(error);
                    }
                }
                BgEvent::ImageLoaded { load_id, image } => {
                    if load_id == self.load_id {
                        let color_img = egui::ColorImage::from_rgba_unmultiplied(
                            [image.width, image.height],
                            &image.rgba,
                        );
                        let tex = ctx.load_texture(
                            format!("quest_{}", image.quest_id),
                            color_img,
                            egui::TextureOptions::LINEAR,
                        );
                        self.textures.insert(image.quest_id, tex);
                    }
                }
                BgEvent::QuestStarted { run_id, quest_id } => {
                    if run_id == self.run_id {
                        self.running_quest_id = Some(quest_id);
                    }
                }
                BgEvent::ProgressUpdated {
                    run_id,
                    quest_id,
                    done,
                    completed,
                } => {
                    if run_id == self.run_id {
                        if let Some(q) = self.quests.iter_mut().find(|item| item.id == quest_id) {
                            q.done = done;
                            if completed && q.status != QuestStatus::Completed {
                                q.status = QuestStatus::Completed;
                                filter_dirty = true;
                            }
                        }
                    }
                }
                BgEvent::QuestEnrolled { quest_id } => {
                    self.pending_quests.remove(&quest_id);
                    if let Some(q) = self.quests.iter_mut().find(|item| item.id == quest_id) {
                        q.status = QuestStatus::Accepted;
                        q.enrolled_at = Some(chrono::Utc::now().to_rfc3339());
                        filter_dirty = true;
                    }
                }
                BgEvent::EnrollFailed { quest_id, error } => {
                    self.pending_quests.remove(&quest_id);
                    self.push_log(format!("Error: {error}"));
                    self.last_error = Some(error);
                }
                BgEvent::RewardClaimed { quest_id } => {
                    self.pending_quests.remove(&quest_id);
                    if let Some(q) = self.quests.iter_mut().find(|item| item.id == quest_id) {
                        q.claimed = true;
                    }
                }
                BgEvent::ClaimFailed { quest_id, error } => {
                    self.pending_quests.remove(&quest_id);
                    self.push_log(format!("Error: {error}"));
                    self.last_error = Some(error);
                }
                BgEvent::QuestFinished { run_id } => {
                    if run_id == self.run_id {
                        self.running_quest_id = None;
                        should_refresh = true;
                    }
                }
            }
        }
        if filter_dirty {
            self.rebuild_filter();
        }
        if should_refresh && !self.token.trim().is_empty() {
            self.trigger_load_quests(ctx);
        }
    }

    fn repaint_notifier(ctx: &egui::Context) -> Arc<dyn Fn() + Send + Sync> {
        let ctx_clone = ctx.clone();
        Arc::new(move || ctx_clone.request_repaint())
    }

    fn trigger_load_quests(&mut self, ctx: &egui::Context) {
        let trimmed = self.token.trim().to_string();
        if trimmed != self.loaded_token {
            self.stop_active_run();
            self.quests.clear();
            self.filtered_indices.clear();
            self.tab_counts = TabCounts::default();
            self.pending_quests.clear();
            self.textures.clear();
            self.loaded_token = trimmed;
        }
        self.last_error = None;
        self.load_id = self.load_id.wrapping_add(1);
        self.is_loading = true;
        let prev_ids: HashSet<String> = self.quests.iter().map(|q| q.id.clone()).collect();
        let cached_textures: HashSet<String> = self.textures.keys().cloned().collect();
        spawn_load_quests(
            LoadQuestsJob {
                load_id: self.load_id,
                token: self.token.clone(),
                net: self.net.clone(),
                prev_ids,
                cached_textures,
            },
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
        || lower.contains("accepted quest")
        || lower.contains("claimed reward")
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

fn card_button(
    ui: &mut egui::Ui,
    text: &str,
    fill: Option<Color32>,
    enabled: bool,
) -> egui::Response {
    let mut btn = egui::Button::new(RichText::new(text).size(14.5).color(TEXT))
        .rounding(Rounding::same(8.0))
        .min_size(Vec2::new(ui.available_width(), 40.0));
    if let Some(f) = fill {
        btn = btn.fill(f);
    }
    ui.add_enabled(enabled, btn)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn cover_uv(tex_size: Vec2, target: Vec2) -> egui::Rect {
    let full = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if tex_size.x <= 0.0 || tex_size.y <= 0.0 || target.y <= 0.0 {
        return full;
    }
    let target_aspect = target.x / target.y;
    let image_aspect = tex_size.x / tex_size.y;
    if image_aspect > target_aspect {
        let w = target_aspect / image_aspect;
        egui::Rect::from_min_max(
            egui::pos2((1.0 - w) / 2.0, 0.0),
            egui::pos2((1.0 + w) / 2.0, 1.0),
        )
    } else {
        let h = image_aspect / target_aspect;
        egui::Rect::from_min_max(
            egui::pos2(0.0, (1.0 - h) / 2.0),
            egui::pos2(1.0, (1.0 + h) / 2.0),
        )
    }
}

fn minutes_label(secs: i64) -> String {
    if secs >= 60 {
        let m = (secs + 30) / 60;
        if m == 1 {
            "1 minute".to_string()
        } else {
            format!("{m} minutes")
        }
    } else {
        format!("{} seconds", secs.max(0))
    }
}

/// Returns (text before the game name, game name, text after it).
fn quest_blurb(
    kind: QuestKind,
    game: &str,
    needed: i64,
    reward: Option<&str>,
) -> (String, String, String) {
    let dur = minutes_label(needed);
    let win = match reward {
        Some(r) => format!("win {r}"),
        None => "claim the reward".to_string(),
    };
    match kind {
        QuestKind::Game => (
            "Play ".to_string(),
            game.to_string(),
            format!(" for {dur} with your Discord client open and {win}."),
        ),
        QuestKind::Video => (
            "Watch a video from ".to_string(),
            game.to_string(),
            format!(" for {dur} and {win}."),
        ),
        QuestKind::Stream => (
            "Stream ".to_string(),
            game.to_string(),
            format!(" for {dur} and {win}."),
        ),
        QuestKind::Activity => (
            "Play ".to_string(),
            game.to_string(),
            format!(" in an Activity for {dur} and {win}."),
        ),
        QuestKind::Other => (
            "Complete the ".to_string(),
            game.to_string(),
            format!(" quest and {win}."),
        ),
    }
}

fn verified_badge(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), egui::Sense::hover());
    let c = rect.center();
    let painter = ui.painter();
    painter.circle_filled(c, 7.0, GREEN);
    painter.add(egui::Shape::line(
        vec![
            c + Vec2::new(-3.0, 0.2),
            c + Vec2::new(-0.8, 2.6),
            c + Vec2::new(3.2, -2.2),
        ],
        Stroke::new(1.6_f32, Color32::WHITE),
    ));
}

fn reward_ring(ui: &mut egui::Ui, frac: f32, completed: bool) -> egui::Response {
    use std::f32::consts::{FRAC_PI_2, TAU};
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(68.0), egui::Sense::hover());
    let c = rect.center();
    let radius = 31.0_f32;
    let painter = ui.painter();
    painter.circle_stroke(c, radius, Stroke::new(4.0_f32, with_alpha(GREEN, 55)));
    let frac = if completed { 1.0 } else { frac.clamp(0.0, 1.0) };
    if frac > 0.0 {
        let steps = ((frac * 90.0).ceil() as usize).max(2);
        let points: Vec<egui::Pos2> = (0..=steps)
            .map(|i| {
                let a = -FRAC_PI_2 + TAU * frac * (i as f32 / steps as f32);
                c + Vec2::new(a.cos(), a.sin()) * radius
            })
            .collect();
        painter.add(egui::Shape::line(points, Stroke::new(4.0_f32, GREEN)));
    }
    painter.circle_filled(c, 24.0, Color32::from_rgb(72, 34, 150));
    painter.circle_stroke(
        c,
        24.0,
        Stroke::new(1.0_f32, Color32::from_rgb(150, 100, 255)),
    );
    let star = Color32::from_rgb(235, 225, 255);
    for (w, h) in [(4.5_f32, 15.0_f32), (15.0, 4.5)] {
        painter.add(egui::Shape::convex_polygon(
            vec![
                c + Vec2::new(0.0, -h),
                c + Vec2::new(w, 0.0),
                c + Vec2::new(0.0, h),
                c + Vec2::new(-w, 0.0),
            ],
            star,
            Stroke::NONE,
        ));
    }
    response
}

fn draw_banner(
    ui: &mut egui::Ui,
    width: f32,
    banner: Option<&egui::TextureHandle>,
    tile: Option<&egui::TextureHandle>,
    game: &str,
    tint: Color32,
) -> egui::Rect {
    let size = Vec2::new(width, BANNER_H);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let top = Rounding {
        nw: 13.0,
        ne: 13.0,
        sw: 0.0,
        se: 0.0,
    };
    if let Some(tex) = banner {
        ui.put(
            rect,
            egui::Image::new(tex)
                .uv(cover_uv(tex.size_vec2(), size))
                .fit_to_exact_size(size)
                .rounding(top),
        );
    } else {
        ui.painter().rect_filled(rect, top, with_alpha(tint, 60));
    }

    let steps = 24_u32;
    let grad_h = 84.0_f32;
    let strip_h = grad_h / steps as f32;
    let painter = ui.painter();
    for i in 0..steps {
        let t = i as f32 / steps as f32;
        let y0 = rect.bottom() - grad_h + grad_h * t;
        let strip = egui::Rect::from_min_max(
            egui::pos2(rect.left(), y0),
            egui::pos2(rect.right(), (y0 + strip_h + 0.5).min(rect.bottom())),
        );
        let alpha = (255.0 * t.powf(1.5)).clamp(0.0, 255.0) as u8;
        painter.rect_filled(strip, Rounding::ZERO, with_alpha(CARD_BG, alpha));
    }

    let mut text_x = rect.left() + 16.0;
    if banner.is_none() {
        if let Some(tex) = tile {
            let tile_rect = egui::Rect::from_min_size(
                egui::pos2(rect.left() + 16.0, rect.bottom() - 16.0 - 56.0),
                Vec2::splat(56.0),
            );
            ui.put(
                tile_rect,
                egui::Image::new(tex)
                    .fit_to_exact_size(Vec2::splat(56.0))
                    .rounding(Rounding::same(10.0)),
            );
            text_x = tile_rect.right() + 12.0;
        }
    }
    let painter = ui.painter();
    let max_w = (rect.right() - text_x - 16.0).max(40.0);
    let title = game.to_uppercase();
    let mut size = 27.0_f32;
    let mut galley =
        painter.layout_no_wrap(title.clone(), FontId::proportional(size), Color32::WHITE);
    while galley.size().x > max_w && size > 15.0 {
        size -= 1.0;
        galley = painter.layout_no_wrap(title.clone(), FontId::proportional(size), Color32::WHITE);
    }
    let pos = egui::pos2(text_x, rect.bottom() - 12.0 - galley.size().y);
    let clip = egui::Rect::from_min_max(
        egui::pos2(text_x, rect.top()),
        egui::pos2(rect.right() - 12.0, rect.bottom()),
    );
    painter
        .with_clip_rect(clip)
        .galley(pos, galley, Color32::WHITE);
    rect
}

enum CardAction {
    Run,
    Stop,
    Enroll,
    Claim,
}

struct CardTextures<'a> {
    banner: Option<&'a egui::TextureHandle>,
    tile: Option<&'a egui::TextureHandle>,
}

struct CardState {
    is_running: bool,
    any_running: bool,
    is_pending: bool,
    speed: u32,
}

fn quest_card(
    ui: &mut egui::Ui,
    q: &QuestItem,
    tex: CardTextures<'_>,
    state: CardState,
) -> Option<CardAction> {
    let kind = q.kind();
    let kind_color = kind_badge_color(kind);
    let status_color = if state.is_running {
        GREEN
    } else {
        status_accent(q.status)
    };
    let game = q.game_title.as_deref().unwrap_or(&q.name).to_string();
    let mut action = None;

    let card = egui::Frame::none()
        .fill(CARD_BG)
        .stroke(Stroke::new(
            1.0_f32,
            if state.is_running {
                with_alpha(GREEN, 170)
            } else {
                BORDER
            },
        ))
        .rounding(Rounding::same(14.0))
        .inner_margin(0.0)
        .show(ui, |ui| {
            let width = ui.available_width();
            let banner_rect = draw_banner(ui, width, tex.banner, tex.tile, &game, kind_color);

            let mut pill_ui =
                ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                    banner_rect.min + Vec2::new(12.0, 10.0),
                    Vec2::new(width - 24.0, 24.0),
                )));
            pill_ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                pill(
                    ui,
                    kind.label(),
                    Color32::WHITE,
                    with_alpha(kind_color, 215),
                );
                let label = if state.is_running {
                    "RUNNING".to_string()
                } else {
                    q.status.label().to_uppercase()
                };
                pill(ui, &label, Color32::WHITE, with_alpha(status_color, 215));
                if q.is_new {
                    pill(ui, "NEW", Color32::WHITE, with_alpha(ORANGE, 230));
                }
            });

            egui::Frame::none()
                .inner_margin(egui::Margin {
                    left: 16.0,
                    right: 16.0,
                    top: 8.0,
                    bottom: 16.0,
                })
                .show(ui, |ui| {
                    ui.set_min_height(BODY_MIN_H);
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 8.0;

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if let Some(publisher) = &q.publisher {
                            ui.label(RichText::new("Promoted by:").color(TEXT_DIM));
                            verified_badge(ui);
                            ui.label(RichText::new(publisher).color(TEXT).strong());
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(ends) = q.ends_label() {
                                ui.label(RichText::new(format!("Ends {ends}")).color(TEXT_DIM));
                            }
                        });
                    });

                    ui.add_space(4.0);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        let ring =
                            reward_ring(ui, q.progress_ratio(), q.status == QuestStatus::Completed);
                        if let Some(raw) = &q.raw_progress {
                            ring.on_hover_text(format!(
                                "Raw progress from Discord:\n{raw}\n\nShown: {} / {} s",
                                q.done, q.needed
                            ));
                        }
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{} QUEST", game.to_uppercase()))
                                        .size(11.0)
                                        .color(ACCENT_HI)
                                        .strong(),
                                )
                                .truncate(),
                            );
                            let reward_text = q
                                .reward_label
                                .as_deref()
                                .map_or_else(|| "Reward".to_string(), str::to_string);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("Claim {reward_text}"))
                                        .size(17.0)
                                        .color(TEXT)
                                        .strong(),
                                )
                                .truncate(),
                            );

                            let (before, name, after) = if q.is_activity_achievement() {
                                let win = match q.reward_label.as_deref() {
                                    Some(r) => format!("win {r}"),
                                    None => "claim the reward".to_string(),
                                };
                                (
                                    "Complete ".to_string(),
                                    game.clone(),
                                    format!(" activity milestones in Discord and {win}."),
                                )
                            } else if q.is_console_only() {
                                let dur = minutes_label(q.needed);
                                let win = match q.reward_label.as_deref() {
                                    Some(r) => format!("win {r}"),
                                    None => "claim the reward".to_string(),
                                };
                                (
                                    "Play ".to_string(),
                                    game.clone(),
                                    format!(" on linked Xbox/PlayStation for {dur} and {win}."),
                                )
                            } else {
                                quest_blurb(kind, &game, q.needed, q.reward_label.as_deref())
                            };
                            let mut job = egui::text::LayoutJob::default();
                            job.wrap.max_width = ui.available_width();
                            let font = FontId::proportional(12.5);
                            let normal = egui::TextFormat {
                                font_id: font.clone(),
                                color: TEXT_DIM,
                                ..Default::default()
                            };
                            let link = egui::TextFormat {
                                font_id: font,
                                color: Color32::from_rgb(0, 150, 255),
                                ..Default::default()
                            };
                            job.append(&before, 0.0, normal.clone());
                            job.append(&name, 0.0, link);
                            job.append(&after, 0.0, normal);
                            ui.label(job);

                            if q.needed > 0 {
                                let detail = if q.is_activity_achievement() {
                                    format!("{} of {} steps", q.done, q.needed)
                                } else {
                                    let left = q.needed - q.done;
                                    if left > 0 {
                                        format!(
                                            "{} of {}  \u{00b7}  {} left",
                                            fmt_secs(q.done),
                                            fmt_secs(q.needed),
                                            fmt_secs(left)
                                        )
                                    } else {
                                        format!("{} of {}", fmt_secs(q.needed), fmt_secs(q.needed))
                                    }
                                };
                                ui.label(RichText::new(detail).small().color(TEXT_FAINT));
                            }
                        });
                    });

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(2.0);

                    if state.is_pending {
                        card_button(ui, "Working...", None, false);
                    } else if q.is_runnable() {
                        if state.is_running {
                            if card_button(ui, "Stop Quest", Some(RED), true).clicked() {
                                action = Some(CardAction::Stop);
                            }
                        } else {
                            let label = if q.is_video() {
                                format!("Run Video ({}x)", state.speed)
                            } else {
                                "Run Quest".to_string()
                            };
                            if card_button(ui, &label, None, !state.any_running).clicked() {
                                action = Some(CardAction::Run);
                            }
                        }
                    } else if q.status == QuestStatus::Accepted {
                        card_button(ui, q.non_runnable_hint(), None, false);
                    } else if q.status == QuestStatus::Available {
                        if card_button(ui, "Accept Quest", Some(ACCENT), true).clicked() {
                            action = Some(CardAction::Enroll);
                        }
                    } else if q.can_claim() {
                        if card_button(ui, "Claim Reward", Some(GREEN), true).clicked() {
                            action = Some(CardAction::Claim);
                        }
                    } else {
                        let done_label = if q.claimed {
                            "Claimed"
                        } else {
                            q.status.label()
                        };
                        card_button(ui, done_label, None, false);
                    }
                });
        });

    if card.response.hovered() {
        ui.painter().rect_stroke(
            card.response.rect,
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
        let counts = self.tab_counts;

        let prev_tab = self.tab;
        let prev_type = self.type_filter;
        let prev_sort = self.sort_mode;
        let prev_hide_expired = self.hide_expired;
        let mut search_changed = false;
        let mut action_run_all = false;
        let mut action_stop = false;

        egui::TopBottomPanel::top("header_panel")
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(18.0, 14.0)),
            )
            .show(ctx, |ui| {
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
                        } else if self.is_loading {
                            ("Syncing", SKY)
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

                egui::Frame::none()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .rounding(Rounding::same(12.0))
                    .inner_margin(egui::Margin::symmetric(12.0, 10.0))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let load_text = if self.is_loading {
                                    "Loading..."
                                } else {
                                    "Load Quests"
                                };
                                let load_btn = egui::Button::new(
                                    RichText::new(load_text).color(Color32::WHITE).strong(),
                                )
                                .fill(ACCENT)
                                .rounding(Rounding::same(8.0))
                                .min_size(Vec2::new(0.0, 32.0));
                                if ui
                                    .add_enabled(!self.is_loading, load_btn)
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    self.trigger_load_quests(ctx);
                                }
                                if ui
                                    .add_enabled(
                                        !self.is_loading,
                                        egui::Button::new("Auto-Detect")
                                            .min_size(Vec2::new(0.0, 32.0)),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    let found = detect_all_discord_tokens();
                                    if let Some(first) = found.first() {
                                        let label = first.label.clone();
                                        let count = found.len();
                                        self.token = first.token.clone();
                                        self.detected_tokens = found;
                                        self.last_error = None;
                                        self.push_log(format!(
                                            "Auto-detected {label} token ({count} account(s) found).",
                                        ));
                                        self.trigger_load_quests(ctx);
                                    } else {
                                        self.detected_tokens.clear();
                                        let msg =
                                            "Could not auto-detect token from local Discord app."
                                                .to_string();
                                        self.push_log(msg.clone());
                                        self.last_error = Some(msg);
                                    }
                                }
                                if chip_button(ui, self.show_network, "Region / Proxy", false)
                                    .clicked()
                                {
                                    self.show_network = !self.show_network;
                                }
                                if self.detected_tokens.len() > 1 {
                                    let selected_label = self
                                        .detected_tokens
                                        .iter()
                                        .find(|d| d.token == self.token.trim())
                                        .map_or_else(|| "Account".to_string(), |d| d.label.clone());
                                    let mut picked_account: Option<String> = None;
                                    egui::ComboBox::from_id_salt("account_combo")
                                        .selected_text(selected_label)
                                        .width(155.0)
                                        .show_ui(ui, |ui| {
                                            for (idx, dt) in self.detected_tokens.iter().enumerate()
                                            {
                                                ui.push_id(idx, |ui| {
                                                    if ui
                                                        .selectable_label(
                                                            self.token.trim() == dt.token,
                                                            &dt.label,
                                                        )
                                                        .clicked()
                                                    {
                                                        picked_account = Some(dt.token.clone());
                                                    }
                                                });
                                            }
                                        });
                                    if let Some(tok) = picked_account {
                                        self.token = tok;
                                        self.trigger_load_quests(ctx);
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
                                        .hint_text("Discord token\u{2026}"),
                                );
                            });
                        });
                    });

                if self.show_network {
                    ui.add_space(4.0);
                    egui::Frame::none()
                        .fill(SURFACE)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("LOCALE")
                                        .size(10.5)
                                        .color(TEXT_FAINT)
                                        .strong(),
                                );
                                let loc_name = LOCALES
                                    .iter()
                                    .find(|(code, _)| *code == self.net.locale)
                                    .map_or_else(
                                        || self.net.locale.clone(),
                                        |(_, name)| (*name).to_string(),
                                    );
                                egui::ComboBox::from_id_salt("locale_combo")
                                    .selected_text(loc_name)
                                    .width(135.0)
                                    .show_ui(ui, |ui| {
                                        for (code, name) in LOCALES {
                                            ui.selectable_value(
                                                &mut self.net.locale,
                                                (*code).to_string(),
                                                format!("{name} ({code})"),
                                            );
                                        }
                                    });

                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("PROXY")
                                        .size(10.5)
                                        .color(TEXT_FAINT)
                                        .strong(),
                                );
                                let proxy_w = (ui.available_width() - 95.0).max(120.0);
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.net.proxy_url)
                                        .desired_width(proxy_w)
                                        .margin(egui::Margin::symmetric(8.0, 5.0))
                                        .hint_text("Optional HTTP proxy (e.g. http://127.0.0.1:7890)"),
                                );
                                if ui
                                    .add_enabled(
                                        !self.is_loading,
                                        egui::Button::new("Apply")
                                            .fill(ACCENT)
                                            .min_size(Vec2::new(72.0, 28.0)),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    self.trigger_load_quests(ctx);
                                }
                            });
                        });
                }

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

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (tab, label, count) in [
                        (Tab::All, "All", counts.all),
                        (Tab::Accepted, "Accepted", counts.accepted),
                        (Tab::Video, "Video", counts.video),
                        (Tab::Available, "Available", counts.available),
                        (Tab::Completed, "Completed", counts.completed),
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
                                .hint_text("Search quests\u{2026}"),
                        );
                        if resp.changed() {
                            search_changed = true;
                        }
                        if let Some(t) = &self.synced_at {
                            ui.label(
                                RichText::new(format!("Synced {t}"))
                                    .small()
                                    .color(TEXT_FAINT),
                            );
                        }
                    });
                });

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

                    ui.add_space(8.0);
                    ui.checkbox(&mut self.hide_expired, "Hide Expired");

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if any_running {
                            let stop_all = egui::Button::new(
                                RichText::new("Stop Queue").color(Color32::WHITE).strong(),
                            )
                            .fill(RED)
                            .rounding(Rounding::same(6.0))
                            .min_size(Vec2::new(0.0, 24.0));
                            if ui
                                .add(stop_all)
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                action_stop = true;
                            }
                        } else if counts.runnable > 0 {
                            let run_all = egui::Button::new(
                                RichText::new(format!("Run All ({})", counts.runnable))
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(GREEN)
                            .rounding(Rounding::same(6.0))
                            .min_size(Vec2::new(0.0, 24.0));
                            if ui
                                .add(run_all)
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                action_run_all = true;
                            }
                        }
                        ui.add_space(6.0);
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
            || self.hide_expired != prev_hide_expired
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
        let mut action_enroll: Option<(String, String)> = None;
        let mut action_claim: Option<(String, String)> = None;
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
                        } else if self.is_loading && self.quests.is_empty() {
                            (
                                "Loading quests...",
                                "Fetching available quests from Discord.",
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
                        ui.add_space(6.0);
                        let avail = (ui.available_width() - 6.0).max(CARD_MIN_W);
                        let cols = (((avail + CARD_GAP) / (CARD_MIN_W + CARD_GAP)).floor()
                            as usize)
                            .max(1);
                        let card_w =
                            ((avail - CARD_GAP * (cols as f32 - 1.0)) / cols as f32).floor();
                        for chunk in self.filtered_indices.chunks(cols) {
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = CARD_GAP;
                                for &idx in chunk {
                                    let q = &self.quests[idx];
                                    let is_this_running =
                                        self.running_quest_id.as_deref() == Some(q.id.as_str());
                                    let is_pending = self.pending_quests.contains(&q.id);
                                    let banner_key = format!("{}#banner", q.id);
                                    let picked = ui
                                        .vertical(|ui| {
                                            ui.set_width(card_w);
                                            ui.push_id(&q.id, |ui| {
                                                quest_card(
                                                    ui,
                                                    q,
                                                    CardTextures {
                                                        banner: self.textures.get(&banner_key),
                                                        tile: self.textures.get(&q.id),
                                                    },
                                                    CardState {
                                                        is_running: is_this_running,
                                                        any_running,
                                                        is_pending,
                                                        speed: self.video_speed,
                                                    },
                                                )
                                            })
                                            .inner
                                        })
                                        .inner;
                                    match picked {
                                        Some(CardAction::Run) => action_run = Some(q.clone()),
                                        Some(CardAction::Stop) => action_stop = true,
                                        Some(CardAction::Enroll) => {
                                            action_enroll = Some((q.id.clone(), q.name.clone()));
                                        }
                                        Some(CardAction::Claim) => {
                                            action_claim = Some((q.id.clone(), q.name.clone()));
                                        }
                                        None => {}
                                    }
                                }
                            });
                            ui.add_space(CARD_GAP);
                        }
                    });
            });

        if action_reset {
            self.tab = Tab::All;
            self.type_filter = TypeFilter::All;
            self.hide_expired = false;
            self.search.clear();
            self.rebuild_filter();
        }
        if action_stop {
            self.stop_active_run();
            self.push_log("Stopping active quest...".to_string());
        }
        if action_run_all {
            let queue: Vec<QuestItem> = self
                .filtered_indices
                .iter()
                .map(|&i| &self.quests[i])
                .filter(|q| q.is_runnable())
                .cloned()
                .collect();
            let queue = if queue.is_empty() {
                self.quests
                    .iter()
                    .filter(|q| q.is_runnable())
                    .cloned()
                    .collect()
            } else {
                queue
            };
            self.start_queue(ctx, queue);
        } else if let Some(q) = action_run {
            self.start_queue(ctx, vec![q]);
        }
        if let Some((qid, qname)) = action_enroll {
            self.pending_quests.insert(qid.clone());
            spawn_enroll_quest(
                self.token.clone(),
                self.net.clone(),
                qid,
                qname,
                self.tx.clone(),
                Self::repaint_notifier(ctx),
            );
        }
        if let Some((qid, qname)) = action_claim {
            self.pending_quests.insert(qid.clone());
            spawn_claim_reward(
                self.token.clone(),
                self.net.clone(),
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
    use super::{fmt_secs, minutes_label, quest_blurb};
    use crate::logic::QuestKind;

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

    #[test]
    fn minutes_label_rounds_and_pluralizes() {
        assert_eq!(minutes_label(900), "15 minutes");
        assert_eq!(minutes_label(60), "1 minute");
        assert_eq!(minutes_label(45), "45 seconds");
    }

    #[test]
    fn game_blurb_matches_discord_wording() {
        let (a, b, c) = quest_blurb(QuestKind::Game, "STALZONE", 900, Some("700 Orbs"));
        assert_eq!(
            format!("{a}{b}{c}"),
            "Play STALZONE for 15 minutes with your Discord client open and win 700 Orbs."
        );
    }
}
