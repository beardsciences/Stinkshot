//! What the History window draws: the sidebar, the header (search, date, folder), notices, the
//! grid of cards and the action bar. Nothing here changes the window: a frame fills in `Asked`
//! (what was clicked) and `GridOut` (what the grid found out), and `HistoryWindow::show` acts
//! on them.

use super::*;

/// What every part of the window draws with.
pub(super) struct Look<'a> {
    pub p: &'a theme::Palette,
    pub accent: Color32,
    pub dark: bool,
    pub now: DateTime<Local>,
    /// Text recognition works: Windows has a language for it.
    pub ocr: bool,
}

/// What was asked for this frame, with the pointer or the keyboard.
#[derive(Default)]
pub(super) struct Asked {
    /// Esc with nothing left to clear: close the window.
    pub close: bool,
    pub filter: Option<Filter>,
    pub date: Option<DateFilter>,
    pub clear_filters: bool,
    pub search_changed: bool,
    pub open_picture: bool,
    pub open_folder: bool,
    pub open_settings: bool,
    /// The retention summary was clicked: Settings > History.
    pub open_retention: bool,
    pub capture_region: bool,
    /// The card that was clicked, and the keys held.
    pub clicked: Option<(ItemId, egui::Modifiers)>,
    /// The card that is being dragged out of the window.
    pub drag: Option<ItemId>,
    pub act: Option<(Act, ItemId)>,
    /// These three are for every marked capture.
    pub copy_marked: bool,
    pub star_marked: bool,
    pub delete_marked: bool,
}

/// The captures to draw, and what the window knows about them.
pub(super) struct Grid<'a> {
    pub look: &'a Look<'a>,
    pub items: &'a [ItemMeta],
    /// There are more captures than `items`.
    pub more: bool,
    pub selected: Option<ItemId>,
    pub marked: &'a BTreeSet<ItemId>,
    /// The search that `items` answer: its words are marked in the snippets.
    pub applied: &'a str,
    /// The card that plays in place, and its picture.
    pub live: Option<(ItemId, egui::TextureId, [usize; 2])>,
    pub requested: &'a HashSet<ThumbKey>,
    pub failed: &'a HashSet<ThumbKey>,
    /// How many more thumbnails may be asked for now.
    pub room: usize,
    pub scroll_to: Option<ItemId>,
    pub scroll_top: bool,
    /// The selected card takes keyboard focus once it is drawn.
    pub follow: bool,
    pub focused_before: Option<ItemId>,
    /// The card whose menu the keyboard opened, and whether it opens this frame.
    pub key_menu: Option<(ItemId, bool)>,
}

impl Grid<'_> {
    fn picked(&self, id: ItemId) -> bool {
        if self.marked.is_empty() {
            self.selected == Some(id)
        } else {
            self.marked.contains(&id)
        }
    }
}

/// What the grid found out while it was drawn.
#[derive(Default)]
pub(super) struct GridOut {
    pub cols: usize,
    pub page_rows: usize,
    /// A card picture's size in physical pixels.
    pub card_px: (u32, u32),
    /// The card under the pointer.
    pub hover: Option<ItemId>,
    /// A card has keyboard focus: this one.
    pub has_focus: bool,
    pub focused_card: Option<ItemId>,
    /// The card that was just given focus and becomes the selected one.
    pub focus_sel: Option<ItemId>,
    pub sel_drawn: bool,
    /// The selected card took the focus (`Grid::follow`).
    pub followed: bool,
    pub key_menu_open: bool,
    /// The end of `items` is in view.
    pub want_more: bool,
    pub to_request: Vec<ThumbKey>,
}

/// The row above the grid: the search box, the date picker, Open Picture and Open Folder.
pub(super) fn draw_header(
    ui: &mut egui::Ui,
    header: Rect,
    look: &Look<'_>,
    search: &mut String,
    take_focus: bool,
    date: DateFilter,
    asked: &mut Asked,
) {
    let p = look.p;
    // Size the folder button and date picker to their text so longer languages fit.
    let text_w = |s: &str, f: egui::FontId| {
        ui.painter()
            .layout_no_wrap(s.to_string(), f, p.text)
            .size()
            .x
    };
    let button_w = |s: &str| (text_w(s, uc::font(13.0)) + 28.0).max(108.0);
    let folder_w = button_w(tr!("history.open_folder"));
    let picture_w = button_w(tr!("shell.open_picture"));
    let combo_font = egui::TextStyle::Button.resolve(ui.style());
    // The combo is as wide as its selected text plus padding and the chevron.
    let combo_w = (text_w(date.label(), combo_font) + 32.0).max(130.0);
    // Laid out at the width the combo drew last frame, so the gaps on both sides stay even
    // (its button adds padding and the chevron to `combo_w`).
    let date_w = ui
        .data(|d| d.get_temp::<f32>(date_width_id(ui)))
        .unwrap_or(combo_w);
    let search_rect = Rect::from_min_max(
        header.min,
        pos2(
            (header.right() - folder_w - picture_w - date_w - 30.0).max(header.left() + 80.0),
            header.bottom(),
        ),
    );
    search_box(ui, search_rect, look, search, take_focus, asked);
    let date_rect = Rect::from_min_size(
        pos2(search_rect.right() + 10.0, header.top()),
        vec2(date_w, 36.0),
    );
    date_picker(ui, date_rect, combo_w, date, asked);
    let picture_rect = Rect::from_min_size(
        pos2(date_rect.right() + 10.0, header.top()),
        vec2(picture_w, 36.0),
    );
    asked.open_picture |= uc::rect_button(
        ui,
        "open_picture",
        picture_rect,
        tr!("shell.open_picture"),
        uc::BtnKind::Neutral,
        true,
        p,
        look.accent,
    )
    .on_hover_text(tr!("history.open_picture.tip", key = "Ctrl+O")) // l10n-ok
    .clicked();
    let folder_rect = Rect::from_min_size(
        pos2(picture_rect.right() + 10.0, header.top()),
        vec2(folder_w, 36.0),
    );
    asked.open_folder |= uc::rect_button(
        ui,
        "open_folder",
        folder_rect,
        tr!("history.open_folder"),
        uc::BtnKind::Neutral,
        true,
        p,
        look.accent,
    )
    .clicked();
}

fn search_box(
    ui: &mut egui::Ui,
    rect: Rect,
    look: &Look<'_>,
    search: &mut String,
    take_focus: bool,
    asked: &mut Asked,
) {
    let p = look.p;
    let search_id = ui.scope_id().with("hist_search");
    let search_focused = ui.memory(|m| m.has_focus(search_id));
    ui.painter().rect_filled(rect, CornerRadius::same(6), p.bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0, p.stroke),
        StrokeKind::Inside,
    );
    ui.painter().rect_filled(
        Rect::from_min_max(
            pos2(rect.left() + 3.0, rect.bottom() - 2.0),
            pos2(rect.right() - 3.0, rect.bottom()),
        ),
        CornerRadius::same(1),
        if search_focused || !search.is_empty() {
            look.accent
        } else {
            p.stroke
        },
    );
    widgets::paint_icon(
        ui.painter(),
        Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), vec2(16.0, 16.0)),
        Icon::Search,
        p.text_secondary,
    );
    // The field fills the box's full height and centres its text (hint and typed text share
    // one alignment), so it sits on the box's centre line at any scale.
    let te_rect = Rect::from_min_max(
        pos2(rect.left() + 38.0, rect.top()),
        pos2((rect.right() - 34.0).max(rect.left() + 39.0), rect.bottom()),
    );
    let te = ui.scope_builder(UiBuilder::new().max_rect(te_rect), |ui| {
        ui.add_sized(
            te_rect.size(),
            egui::TextEdit::singleline(search)
                .id(search_id)
                .frame(egui::Frame::NONE)
                .margin(egui::Margin::ZERO)
                .align(egui::Align2::LEFT_CENTER)
                .hint_text(egui::RichText::new(tr!("history.search.hint")).color(p.text_tertiary))
                .font(uc::font(14.0))
                .min_size(te_rect.size())
                .desired_width(te_rect.width()),
        )
    });
    crate::a11y::name_from_placeholder(&te.inner);
    if take_focus {
        te.inner.request_focus();
        uc::select_all(ui.ctx(), search_id, search);
    }
    asked.search_changed |= te.inner.changed();
    if !search.is_empty() {
        let cr =
            Rect::from_center_size(pos2(rect.right() - 18.0, rect.center().y), vec2(24.0, 24.0));
        let cresp = ui.interact(cr, ui.scope_id().with("hist_search_clear"), Sense::click());
        crate::a11y::role(&cresp, egui::accesskit::Role::Button);
        if cresp.hovered() {
            let hover_fill = if look.dark {
                Color32::from_white_alpha(10)
            } else {
                Color32::from_black_alpha(8)
            };
            ui.painter()
                .rect_filled(cr, CornerRadius::same(5), hover_fill);
        }
        widgets::paint_icon(
            ui.painter(),
            Rect::from_center_size(cr.center(), vec2(12.0, 12.0)),
            Icon::Close,
            p.text_secondary,
        );
        if cresp.on_hover_text(tr!("history.search.clear")).clicked() {
            search.clear();
            asked.search_changed = true;
            // The x goes away with the text: the keyboard stays in the field.
            te.inner.request_focus();
        }
    }
}

/// Where the width that the date picker drew last frame is kept.
fn date_width_id(ui: &egui::Ui) -> egui::Id {
    ui.scope_id().with("hist_date_w")
}

fn date_picker(ui: &mut egui::Ui, rect: Rect, combo_w: f32, date: DateFilter, asked: &mut Asked) {
    let width_id = date_width_id(ui);
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().interact_size.y = 36.0;
            let mut d = date;
            let combo = egui::ComboBox::from_id_salt("hist_date")
                .icon(widgets::combo_chevron)
                .selected_text(d.label())
                .width(combo_w - 28.0)
                .show_ui(ui, |ui| {
                    crate::theme::popup_rows(ui);
                    for opt in DateFilter::ALL {
                        if ui.selectable_value(&mut d, opt, opt.label()).clicked() {
                            widgets::close_combo(ui);
                        }
                    }
                });
            widgets::combo_refocus(&combo.response);
            crate::a11y::name(&combo.response, tr!("history.date.filter"));
            let drawn = combo.response.rect.width();
            if (drawn - rect.width()).abs() > 0.5 {
                ui.data_mut(|d| d.insert_temp(width_id, drawn));
                ui.ctx().request_repaint();
            }
            if d != date {
                asked.date = Some(d);
            }
        },
    );
}

/// The number of results, and what is wrong: no text recognition, History could not be read.
/// Returns where the grid starts.
pub(super) fn draw_notices(
    ui: &mut egui::Ui,
    inner: Rect,
    mut top: f32,
    look: &Look<'_>,
    results: Option<String>,
    error: Option<&str>,
) -> f32 {
    let p = look.p;
    if let Some(line) = &results {
        let r = ui.painter().text(
            pos2(inner.left(), top),
            Align2::LEFT_TOP,
            line,
            uc::font(13.0),
            p.text_secondary,
        );
        crate::a11y::painted_label(ui, "results", r, line);
        top += 24.0 * theme::text_scale_now();
    }
    if !look.ocr && results.is_some() {
        // Text search needs a recognition language (not worth a nag while there is nothing to
        // search); the button opens the Windows page that adds one, like Settings > History.
        let label = tr!("history.no_ocr.add");
        let btn_w = ui
            .painter()
            .layout_no_wrap(label.to_string(), uc::font(13.0), p.text)
            .size()
            .x
            + 28.0;
        let g = ui.painter().layout(
            tr!("history.no_ocr").to_string(),
            uc::font(12.0),
            p.text_secondary,
            (inner.width() - 28.0 - btn_w - 12.0).max(80.0),
        );
        let r = Rect::from_min_size(
            pos2(inner.left(), top),
            vec2(inner.width(), (g.size().y + 20.0).max(48.0)),
        );
        uc::card(ui, r, 8, p.card, p.stroke);
        crate::a11y::painted_label(ui, "no_ocr", r, tr!("history.no_ocr"));
        let text_y = r.center().y - g.size().y / 2.0;
        ui.painter()
            .galley(pos2(r.left() + 14.0, text_y), g, p.text_secondary);
        let br = Rect::from_min_size(
            pos2(r.right() - 8.0 - btn_w, r.center().y - 16.0),
            vec2(btn_w, 32.0),
        );
        if uc::rect_button(
            ui,
            "no_ocr_add",
            br,
            label,
            uc::BtnKind::Neutral,
            true,
            p,
            look.accent,
        )
        .clicked()
            && let Err(e) = stinkshot_platform::system::open_path(std::path::Path::new(
                crate::settings_ui::LANGUAGE_SETTINGS_URI,
            ))
        {
            log::warn!("open language settings: {e:#}");
        }
        top = r.bottom() + 12.0;
    }
    if let Some(err) = error {
        let g = ui.painter().layout(
            err.to_owned(),
            uc::font(12.0),
            p.danger,
            inner.width() - 28.0,
        );
        let r = Rect::from_min_size(
            pos2(inner.left(), top),
            vec2(inner.width(), g.size().y + 20.0),
        );
        ui.painter()
            .rect_filled(r, CornerRadius::same(8), uc::with_alpha(p.danger, 28));
        ui.painter().galley(r.min + vec2(14.0, 10.0), g, p.danger);
        crate::a11y::painted_label(ui, "load_error", r, err);
        top = r.bottom() + 12.0;
    }
    top
}

/// No captures at all, or none that match the search and filters.
pub(super) fn draw_empty(
    ui: &mut egui::Ui,
    grid_rect: Rect,
    look: &Look<'_>,
    total_empty: bool,
    hotkey: &str,
    asked: &mut Asked,
) {
    let p = look.p;
    let c = Rect::from_center_size(
        grid_rect.center(),
        vec2(grid_rect.width().min(460.0), 220.0),
    );
    let (icon, title, body) = if total_empty {
        (
            Icon::History,
            tr!("history.empty.title").to_string(),
            empty_hint(hotkey),
        )
    } else {
        (
            Icon::Search,
            tr!("history.nomatch.title").to_string(),
            tr!("history.nomatch.body").to_string(),
        )
    };
    // No captures at all: the logo turning slowly (one turn per 12 s, like the About page). No
    // search results, or no logo frames yet: an icon on a soft disc, so the empty state still
    // has a focal point.
    let ctx = ui.ctx().clone();
    let orb = total_empty
        .then(|| {
            let t = ctx.input(|i| i.time);
            crate::logo_anim::orb_at(&ctx, 6.0 / crate::logo_anim::FRAMES as f64 + t / 12.0)
        })
        .flatten();
    if let Some(tex) = orb {
        let side = 92.0;
        ui.painter().image(
            tex,
            Rect::from_center_size(pos2(c.center().x, c.top() + 14.0), vec2(side, side)),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        if crate::logo_anim::animations_on() {
            crate::logo_anim::request_frame(&ctx, std::time::Duration::from_millis(33));
        }
    } else {
        ui.painter().circle_filled(
            pos2(c.center().x, c.top() + 20.0),
            34.0,
            theme::subtle_fill(look.dark, 1),
        );
        widgets::paint_icon(
            ui.painter(),
            Rect::from_center_size(pos2(c.center().x, c.top() + 20.0), vec2(36.0, 36.0)),
            icon,
            p.text_secondary,
        );
    }
    let r = ui.painter().text(
        pos2(c.center().x, c.top() + 70.0),
        Align2::CENTER_TOP,
        &title,
        theme::semibold(20.0),
        p.text,
    );
    crate::a11y::painted_label(ui, "empty", r, &format!("{title}. {body}"));
    // Centre every wrapped line, not just the block.
    let mut job =
        egui::text::LayoutJob::simple(body, uc::font(13.0), p.text_secondary, c.width().min(400.0));
    job.halign = egui::Align::Center;
    job.round_output_to_gui = true;
    let g = ui.painter().layout_job(job);
    let gh = g.size().y;
    ui.painter()
        .galley(pos2(c.center().x, c.top() + 102.0), g, p.text_secondary);
    let b = Rect::from_center_size(
        pos2(c.center().x, c.top() + 102.0 + gh + 36.0),
        vec2(180.0, 34.0),
    );
    if total_empty {
        if uc::rect_button(
            ui,
            "empty_capture",
            b,
            tr!("history.empty.capture"),
            uc::BtnKind::Accent,
            true,
            p,
            look.accent,
        )
        .clicked()
        {
            asked.capture_region = true;
        }
    } else if uc::rect_button(
        ui,
        "empty_clear",
        b,
        tr!("history.clear_filters"),
        uc::BtnKind::Neutral,
        true,
        p,
        look.accent,
    )
    .clicked()
    {
        asked.clear_filters = true;
    }
}

/// The cards. Only the rows near the visible part are laid out.
pub(super) fn draw_grid(
    ui: &mut egui::Ui,
    rect: Rect,
    g: &Grid<'_>,
    textures: &mut Lru<ThumbKey, egui::TextureHandle>,
    asked: &mut Asked,
    out: &mut GridOut,
) {
    ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
        let mut area = ScrollArea::vertical()
            .id_salt("hist_grid")
            .wheel_scroll_multiplier(uc::wheel_multiplier(rect.height()))
            .auto_shrink([false, false]);
        if g.scroll_top {
            area = area.vertical_scroll_offset(0.0);
        }
        area.show_viewport(ui, |ui, viewport| {
            let avail_w = ui.available_width();
            let (cols, card_w) = grid_layout(avail_w, MIN_CARD_W, GAP);
            out.cols = cols;
            let nrows = g.items.len().div_ceil(cols);
            let pitch = card_h() + GAP;
            out.page_rows = ((viewport.height() / pitch) as usize).max(1);
            let total_h = nrows as f32 * pitch;
            let (full, _) = ui.allocate_exact_size(vec2(avail_w, total_h), Sense::hover());
            let cell = |i: usize| {
                let (row, col) = (i / cols, i % cols);
                Rect::from_min_size(
                    full.min + vec2(col as f32 * (card_w + GAP), row as f32 * pitch),
                    vec2(card_w, card_h()),
                )
            };
            if let Some(id) = g.scroll_to
                && let Some(i) = g.items.iter().position(|m| m.id == id)
            {
                ui.scroll_to_rect(cell(i).expand(GAP / 2.0), None);
            }
            let rows = visible_rows(viewport.min.y, viewport.height(), pitch, nrows, 1);
            if rows.end >= nrows.saturating_sub(1) && g.more {
                out.want_more = true;
            }
            for row in rows {
                for col in 0..cols {
                    let i = row * cols + col;
                    let Some(m) = g.items.get(i) else { break };
                    let r = cell(i);
                    if !ui.is_rect_visible(r) {
                        continue;
                    }
                    draw_card(ui, r, m, g, textures, asked, out);
                }
            }
        });
    });
}

/// One card: its picture (asked for when missing), focus, buttons, clicks and menu.
fn draw_card(
    ui: &mut egui::Ui,
    r: Rect,
    m: &ItemMeta,
    g: &Grid<'_>,
    textures: &mut Lru<ThumbKey, egui::TextureHandle>,
    asked: &mut Asked,
    out: &mut GridOut,
) {
    let key = ThumbKey {
        id: m.id,
        bytes: m.bytes,
    };
    out.sel_drawn |= g.selected == Some(m.id);
    let live = g.live.filter(|(id, ..)| *id == m.id);
    let tex = match live {
        Some((_, t, size)) => Some((t, size)),
        None => textures.get(&key).map(|t| (t.id(), t.size())),
    };
    // Videos too: one is stored when the recording is saved, and a missing one just fails once.
    if tex.is_none()
        && !g.requested.contains(&key)
        && !g.failed.contains(&key)
        && out.to_request.len() < g.room
    {
        out.to_request.push(key);
    }
    let resp = ui.interact(
        r,
        ui.scope_id().with(("hist_card", m.id)),
        Sense::click_and_drag(),
    );
    if resp.drag_started_by(egui::PointerButton::Primary) {
        asked.drag = Some(m.id);
    }
    crate::a11y::describe_with(
        &resp,
        egui::accesskit::Role::ListBoxOption,
        Some(g.picked(m.id)),
        || crate::a11y::item_name(m),
    );
    out.has_focus |= resp.has_focus();
    // Focus and selection are one cursor: Tab onto a card selects it, the arrows move the
    // selection (not egui's focus) and the ring follows.
    if resp.has_focus() {
        ui.memory_mut(|mem| {
            mem.set_focus_lock_filter(
                resp.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                },
            )
        });
    }
    if g.follow {
        if g.selected == Some(m.id) {
            resp.request_focus();
            out.followed = true;
            out.has_focus = true;
        } else if resp.has_focus() {
            // The card left behind gives up the keyboard, or Enter would click it as well.
            resp.surrender_focus();
        }
    } else if resp.has_focus() && g.focused_before != Some(m.id) && g.selected != Some(m.id) {
        // Newly focused (Tab, or a screen reader's focus action, which never reports
        // `gained_focus`).
        out.focus_sel = Some(m.id);
    }
    if resp.has_focus() {
        out.focused_card = Some(m.id);
    }
    // The star and trash buttons sit on top of the card and take its hover, so
    // `resp.hovered()` alone goes false over them; the buttons would hide, the card would get
    // the hover back and they'd flash every frame.
    let hovered = resp.hovered() || ui.rect_contains_pointer(r);
    if hovered {
        out.hover = Some(m.id);
    }
    let ppp = ui.ctx().pixels_per_point();
    out.card_px = (
        (r.width() * ppp).round() as u32,
        (THUMB_H * ppp).round() as u32,
    );
    paint_card(
        ui,
        r,
        m,
        tex,
        g.look.p,
        theme::accent_fg(g.look.accent, g.look.dark),
        g.picked(m.id),
        hovered,
        g.look.now,
        g.failed.contains(&key),
        g.applied,
        live.is_some(),
    );
    if m.starred || hovered {
        let (icon, tint, label) = if m.starred {
            (
                Icon::StarFilled,
                Some(STAR_COLOR),
                tr!("history.act.unstar"),
            )
        } else {
            (Icon::Star, None, tr!("history.act.star"))
        };
        let at = pos2(r.right() - 24.0, r.top() + 24.0);
        if card_button(ui, at, ("hist_star", m.id), icon, tint, label) {
            asked.act = Some((Act::ToggleStar, m.id));
            asked.clicked = Some((m.id, egui::Modifiers::NONE));
            return;
        }
    }
    // Starred captures get no Delete button (deleting them still works from the menu and the
    // action bar, with the starred warning).
    if hovered && !m.starred {
        let at = pos2(r.right() - 60.0, r.top() + 24.0);
        let label = tr!("history.act.delete");
        if card_button(ui, at, ("hist_del", m.id), Icon::Trash, None, label) {
            asked.act = Some((Act::Delete, m.id));
            asked.clicked = Some((m.id, egui::Modifiers::NONE));
            return;
        }
    }
    if resp.clicked() {
        asked.clicked = Some((m.id, ui.input(|i| i.modifiers)));
    } else if resp.secondary_clicked() {
        asked.clicked = Some((m.id, egui::Modifiers::NONE));
    }
    if resp.double_clicked() {
        asked.act = Some((primary_act(m), m.id));
    }
    // The Menu key opens it on the card, a right click under the pointer.
    let by_key = g.key_menu.filter(|(id, _)| *id == m.id);
    let mut first = by_key.is_some_and(|(_, opens)| opens);
    let mut menu = egui::Popup::context_menu(&resp);
    if by_key.is_some() {
        menu = menu.at_position(r.min + vec2(16.0, 48.0));
    }
    if first {
        menu = menu.open_memory(Some(egui::SetOpenCommand::Bool(true)));
    }
    let shown = menu.show(|ui| {
        crate::theme::menu_rows(ui);
        for act in Act::MENU {
            let enabled = act.enabled(m, g.look.ocr);
            let b = ui.add_enabled(enabled, egui::Button::new(act.label(m)));
            if enabled && std::mem::take(&mut first) {
                b.request_focus();
            }
            let b = match act.disabled_reason(m, g.look.ocr) {
                Some(why) => b.on_disabled_hover_text(why),
                None => b,
            };
            if b.clicked() {
                asked.act = Some((act, m.id));
                asked.clicked = Some((m.id, egui::Modifiers::NONE));
                ui.close();
            }
        }
    });
    out.key_menu_open |= by_key.is_some() && shown.is_some();
}

/// A round button on a card's picture. True when it was clicked.
fn card_button(
    ui: &mut egui::Ui,
    center: egui::Pos2,
    id: (&str, ItemId),
    icon: Icon,
    tint: Option<Color32>,
    label: &str,
) -> bool {
    let r = Rect::from_center_size(center, vec2(30.0, 30.0));
    let resp = ui.interact(r, ui.scope_id().with(id), Sense::CLICK);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let (back, front) = if resp.hovered() {
        (235, 255)
    } else {
        (205, 215)
    };
    ui.painter()
        .circle_filled(r.center(), 15.0, Color32::from_black_alpha(back));
    widgets::paint_icon(
        ui.painter(),
        Rect::from_center_size(r.center(), vec2(18.0, 18.0)),
        icon,
        tint.unwrap_or(Color32::from_white_alpha(front)),
    );
    resp.on_hover_text(label).clicked()
}

/// The bar under the grid for several marked captures: how many, and what to do with all.
pub(super) fn draw_marked_bar(ui: &mut egui::Ui, rect: Rect, g: &Grid<'_>, asked: &mut Asked) {
    let p = g.look.p;
    uc::card(ui, rect, 8, p.card, p.stroke);
    let picked: Vec<&ItemMeta> = g
        .items
        .iter()
        .filter(|m| g.marked.contains(&m.id))
        .collect();
    let bytes: u64 = picked.iter().map(|m| m.bytes).sum();
    let all_starred = picked.iter().all(|m| m.starred);
    let count = tr!("history.multi.count", n = g.marked.len());
    let r = ui.painter().text(
        pos2(rect.left() + 14.0, rect.top() + 10.0),
        Align2::LEFT_TOP,
        &count,
        uc::font(13.0),
        p.text,
    );
    crate::a11y::painted_label(ui, "multi_count", r, &count);
    ui.painter().text(
        pos2(
            rect.left() + 14.0,
            rect.top() + 10.0 + 21.0 * theme::text_scale_now(),
        ),
        Align2::LEFT_TOP,
        uc::fmt_bytes(bytes),
        uc::font(12.0),
        p.text_tertiary,
    );
    let row_w = 3.0 * 34.0 + 2.0 * 4.0;
    let btns = Rect::from_min_max(
        pos2(rect.right() - 10.0 - row_w, rect.top()),
        pos2(rect.right() - 10.0, rect.bottom()),
    );
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(btns)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let (icon, tip) = if all_starred {
                (Icon::StarFilled, tr!("history.multi.unstar"))
            } else {
                (Icon::Star, tr!("history.multi.star"))
            };
            asked.copy_marked |=
                widgets::icon_button(ui, Icon::Copy, tr!("history.multi.copy"), false).clicked();
            asked.star_marked = widgets::icon_button(ui, icon, tip, all_starred).clicked();
            asked.delete_marked =
                widgets::icon_button(ui, Icon::Trash, tr!("history.act.delete"), false).clicked();
        },
    );
}

/// The bar under the grid for the selected capture: what it is, and its actions.
pub(super) fn draw_action_bar(
    ui: &mut egui::Ui,
    rect: Rect,
    look: &Look<'_>,
    m: &ItemMeta,
    asked: &mut Asked,
) {
    let p = look.p;
    uc::card(ui, rect, 8, p.card, p.stroke);
    // Laid out left to right so Tab runs from the primary button to Delete; the row is pushed
    // to the right edge by its known width and the text gets what is left.
    let primary = primary_act(m);
    let primary_label = primary.label(m);
    let row_w = widgets::accent_button_width(ui, primary_label) + 6.0 * (34.0 + 4.0);
    let text_x = rect.left() + 14.0;
    let btns = Rect::from_min_max(
        pos2((rect.right() - 10.0 - row_w).max(text_x), rect.top()),
        pos2(rect.right() - 10.0, rect.bottom()),
    );
    let text_w = btns.left() - 12.0 - text_x;
    let details = format!(
        "{} \u{b7} {}",
        item_meta_line(m, look.now),
        uc::fmt_bytes(m.bytes)
    );
    for (y, text, font, color) in [
        (0.0, item_title(m), uc::font(13.0), p.text),
        (21.0, details, uc::font(12.0), p.text_tertiary),
    ] {
        let g = uc::one_line(ui.painter(), text, font, color, text_w);
        let y = rect.top() + 10.0 + y * theme::text_scale_now();
        ui.painter().galley(pos2(text_x, y), g, color);
    }
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(btns)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if widgets::accent_button(ui, primary_label).clicked() {
                asked.act = Some((primary, m.id));
            }
            let mut icon_act = |ui: &mut egui::Ui, act: Act, icon: Icon, selected_look: bool| {
                let enabled = act.enabled(m, look.ocr);
                let tip = act
                    .disabled_reason(m, look.ocr)
                    .map(|w| format!("{} ({w})", act.label(m)))
                    .unwrap_or_else(|| act.label(m).to_string());
                let r = ui
                    .add_enabled_ui(enabled, |ui| {
                        widgets::icon_button(ui, icon, &tip, selected_look)
                    })
                    .inner;
                if r.clicked() {
                    asked.act = Some((act, m.id));
                }
            };
            icon_act(ui, Act::Pin, Icon::Pin, false);
            icon_act(ui, Act::CopyImage, Icon::Copy, false);
            icon_act(ui, Act::CopyText, Icon::Ocr, false);
            icon_act(ui, Act::Reveal, Icon::Folder, false);
            icon_act(
                ui,
                Act::ToggleStar,
                if m.starred {
                    Icon::StarFilled
                } else {
                    Icon::Star
                },
                m.starred,
            );
            icon_act(ui, Act::Delete, Icon::Trash, false);
        },
    );
}

/// A snippet as one line of text: matched words in the main text color and semibold, the
/// rest in the tertiary grey.
fn snippet_job(s: &Snippet, p: &theme::Palette) -> egui::text::LayoutJob {
    let plain = egui::TextFormat::simple(uc::font(12.0), p.text_tertiary);
    let mark = egui::TextFormat::simple(theme::semibold(12.0), p.text);
    let mut job = egui::text::LayoutJob::default();
    let mut at = 0;
    for r in &s.marks {
        job.append(&s.text[at..r.start], 0.0, plain.clone());
        job.append(&s.text[r.clone()], 0.0, mark.clone());
        at = r.end;
    }
    job.append(&s.text[at..], 0.0, plain);
    job
}

/// What the sidebar shows.
pub(super) struct Sidebar<'a> {
    pub look: &'a Look<'a>,
    pub stats: &'a Stats,
    pub filter: &'a Filter,
    /// Source apps with their capture counts.
    pub apps: &'a [(String, u64)],
    /// "Keeping 30 days · 1.2 GB used".
    pub retention: &'a str,
}

/// One sidebar row: the selection or hover fill, the label on one line with an ellipsis,
/// and the count at the right.
fn paint_nav_row(ui: &egui::Ui, s: &Sidebar<'_>, r: Rect, hovered: bool, row: (String, u64, bool)) {
    let (label, count, active) = row;
    let fill = |strong: u8, soft: u8| {
        if s.look.dark {
            Color32::from_white_alpha(strong)
        } else {
            Color32::from_black_alpha(soft)
        }
    };
    if active {
        ui.painter()
            .rect_filled(r, CornerRadius::same(6), fill(18, 14));
        ui.painter().rect_filled(
            Rect::from_min_size(pos2(r.left() + 2.0, r.center().y - 8.0), vec2(3.0, 16.0)),
            CornerRadius::same(2),
            s.look.accent,
        );
    } else if hovered {
        ui.painter()
            .rect_filled(r, CornerRadius::same(6), fill(10, 8));
    }
    let g = uc::one_line(
        ui.painter(),
        label,
        uc::font(13.0),
        s.look.p.text,
        r.width() - 20.0 - 52.0,
    );
    ui.painter().galley(
        pos2(r.left() + 12.0, r.center().y - g.size().y / 2.0),
        g,
        s.look.p.text,
    );
    ui.painter().text(
        pos2(r.right() - 10.0, r.center().y),
        Align2::RIGHT_CENTER,
        uc::fmt_thousands(count),
        uc::font(13.0),
        s.look.p.text_tertiary,
    );
}

/// The sidebar: All Captures, Starred and Recordings, the source apps (scrolling), the
/// retention summary and the link to Settings.
pub(super) fn draw_sidebar(ui: &mut egui::Ui, sidebar: Rect, s: &Sidebar<'_>, asked: &mut Asked) {
    let p = s.look.p;
    let mut y = sidebar.top() + 8.0;
    let fixed = [
        (tr!("history.nav.all"), s.stats.count, Filter::All, "all"),
        (
            tr!("history.nav.starred"),
            s.stats.starred,
            Filter::Starred,
            "starred",
        ),
        (
            tr!("history.nav.recordings"),
            s.stats.recordings,
            Filter::Recordings,
            "rec",
        ),
    ];
    for (label, count, filter, id) in fixed {
        let r = Rect::from_min_size(
            pos2(sidebar.left() + 12.0, y),
            vec2(sidebar.width() - 24.0, SIDEBAR_ROW_H),
        );
        y += SIDEBAR_ROW_H + SIDEBAR_ROW_GAP;
        let resp = ui.interact(
            r,
            ui.scope_id().with(("hist_nav", id.to_string())),
            Sense::click(),
        );
        let active = *s.filter == filter;
        crate::a11y::describe(&resp, egui::accesskit::Role::Tab, label, Some(active));
        paint_nav_row(ui, s, r, resp.hovered(), (label.to_string(), count, active));
        if resp.clicked() {
            asked.filter = Some(filter);
        }
    }
    y += 14.0;
    // No heading over an empty list.
    if !s.apps.is_empty() {
        let r = ui.painter().text(
            pos2(sidebar.left() + 22.0, y),
            Align2::LEFT_TOP,
            tr!("history.nav.source_app"),
            uc::font(12.0),
            p.text_tertiary,
        );
        crate::a11y::painted_label(ui, "source_app", r, tr!("history.nav.source_app"));
    }
    y += 24.0;

    // Footer first so the app list knows how much room it has.
    let footer_g = ui.painter().layout(
        s.retention.to_owned(),
        uc::font(12.0),
        p.text_tertiary,
        sidebar.width() - 44.0,
    );
    let footer_h = footer_g.size().y + 24.0;
    // Link to Settings at the very bottom (same place as Settings' link to History).
    if uc::sidebar_link(
        ui,
        sidebar,
        Icon::Settings,
        tr!("history.nav.settings"),
        "Ctrl+,",                                         // l10n-ok
        &tr!("history.nav.settings_tip", key = "Ctrl+,"), // l10n-ok
        s.look.dark,
    )
    .clicked()
    {
        asked.open_settings = true;
    }
    let footer_top = uc::sidebar_link_top(sidebar) - footer_h + 8.0;
    // The retention summary links straight to Settings > History, where it is changed.
    let footer_link = Rect::from_min_size(
        pos2(sidebar.left() + 12.0, footer_top + 4.0),
        vec2(sidebar.width() - 24.0, footer_g.size().y + 16.0),
    );
    let footer_resp = ui
        .interact(
            footer_link,
            ui.scope_id().with("hist_retention"),
            Sense::click(),
        )
        .on_hover_text(tr!("history.retention.tip"));
    crate::a11y::role(&footer_resp, egui::accesskit::Role::Link);
    if footer_resp.hovered() {
        ui.painter().rect_filled(
            footer_link,
            CornerRadius::same(6),
            theme::subtle_fill(
                s.look.dark,
                1 + footer_resp.is_pointer_button_down_on() as u8,
            ),
        );
    }
    if footer_resp.clicked() {
        asked.open_retention = true;
    }
    ui.painter().galley(
        pos2(sidebar.left() + 22.0, footer_top + 12.0),
        footer_g,
        if footer_resp.hovered() {
            p.text_secondary
        } else {
            p.text_tertiary
        },
    );
    let list_rect = Rect::from_min_max(
        pos2(sidebar.left(), y),
        pos2(sidebar.right(), (footer_top - 4.0).max(y)),
    );
    ui.scope_builder(UiBuilder::new().max_rect(list_rect), |ui| {
        ScrollArea::vertical()
            .id_salt("hist_apps")
            .wheel_scroll_multiplier(uc::wheel_multiplier(list_rect.height()))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // The same pitch as the rows above: no item spacing on top of the gap.
                ui.spacing_mut().item_spacing.y = 0.0;
                for (name, count) in s.apps {
                    let active = matches!(s.filter, Filter::App(a) if a == name);
                    let r = Rect::from_min_size(
                        pos2(sidebar.left() + 12.0, ui.cursor().top()),
                        // As wide as the rows above (counts line up); the scroll bar has the
                        // 12 pt beside them.
                        vec2(sidebar.width() - 24.0, SIDEBAR_ROW_H),
                    );
                    ui.allocate_rect(r, Sense::hover());
                    let resp = ui.interact(
                        r,
                        ui.scope_id().with(("hist_app", name.as_str())),
                        Sense::click(),
                    );
                    crate::a11y::describe_with(
                        &resp,
                        egui::accesskit::Role::Tab,
                        Some(active),
                        || pretty_app(name),
                    );
                    paint_nav_row(ui, s, r, resp.hovered(), (pretty_app(name), *count, active));
                    if resp.clicked() {
                        asked.filter = Some(Filter::App(name.clone()));
                    }
                    ui.add_space(SIDEBAR_ROW_GAP);
                }
                uc::follow_focus(ui);
            });
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_card(
    ui: &mut egui::Ui,
    r: Rect,
    m: &ItemMeta,
    tex: Option<(egui::TextureId, [usize; 2])>,
    p: &theme::Palette,
    accent: Color32,
    selected: bool,
    hovered: bool,
    now: DateTime<Local>,
    failed: bool,
    search: &str,
    live: bool,
) {
    let painter = ui.painter().clone();
    painter.rect_filled(r, CornerRadius::same(8), p.card);
    let thumb = Rect::from_min_size(r.min, vec2(r.width(), THUMB_H));
    let top_round = CornerRadius {
        nw: 8,
        ne: 8,
        sw: 0,
        se: 0,
    };
    painter.rect_filled(thumb, top_round, p.bg);
    match tex {
        Some((id, size)) => {
            let (u0, v0, u1, v1) = uc::cover_uv(
                (size[0] as f32, size[1] as f32),
                thumb.width(),
                thumb.height(),
            );
            painter.add(
                egui::epaint::RectShape::filled(thumb, top_round, Color32::WHITE)
                    .with_texture(id, Rect::from_min_max(pos2(u0, v0), pos2(u1, v1))),
            );
        }
        None => {
            if failed {
                // No thumbnail will ever arrive: show the type instead of a spinner.
                let label = match m.kind {
                    ItemKind::Video => "MP4",
                    ItemKind::Gif => "GIF",
                    ItemKind::Image => tr!("history.thumb.unavailable"),
                };
                painter.text(
                    thumb.center() + vec2(0.0, 22.0),
                    Align2::CENTER_CENTER,
                    label,
                    uc::font(12.0),
                    p.text_tertiary,
                );
                widgets::paint_icon(
                    &painter,
                    Rect::from_center_size(thumb.center() - vec2(0.0, 8.0), vec2(28.0, 28.0)),
                    if m.kind == ItemKind::Image {
                        Icon::Search
                    } else {
                        Icon::Play
                    },
                    p.text_tertiary,
                );
            } else {
                // Loading shimmer: static soft bars so a screenful of cards does not repaint forever.
                let bar = |y: f32, w: f32, a: u8| {
                    painter.rect_filled(
                        Rect::from_min_size(
                            thumb.min + vec2(18.0, y),
                            vec2(thumb.width() * w, 8.0),
                        ),
                        CornerRadius::same(3),
                        p.text.gamma_multiply(a as f32 / 255.0),
                    );
                };
                bar(22.0, 0.6, 22);
                bar(38.0, 0.4, 14);
            }
        }
    }
    if m.kind != ItemKind::Image {
        // Play badge (not over a card that is already playing) + kind tag.
        if !live {
            painter.circle_filled(thumb.center(), 20.0, Color32::from_black_alpha(150));
            widgets::paint_icon(
                &painter,
                Rect::from_center_size(thumb.center(), vec2(18.0, 18.0)),
                Icon::Play,
                Color32::WHITE,
            );
        }
        let tag = if m.kind == ItemKind::Gif {
            "GIF"
        } else {
            "MP4"
        };
        let g = painter.layout_no_wrap(tag.to_string(), uc::font(11.0), Color32::WHITE);
        let tr = Rect::from_min_size(
            pos2(thumb.left() + 8.0, thumb.bottom() - 8.0 - g.size().y - 6.0),
            g.size() + vec2(10.0, 6.0),
        );
        painter.rect_filled(tr, CornerRadius::same(4), Color32::from_black_alpha(160));
        painter.galley(tr.min + vec2(5.0, 3.0), g, Color32::WHITE);
    }

    // Info block.
    let text_w = r.width() - 24.0;
    let g = uc::one_line(&painter, item_title(m), uc::font(13.0), p.text, text_w);
    painter.galley(pos2(r.left() + 12.0, thumb.bottom() + 10.0), g, p.text);
    // While searching, the second line shows why the capture matched (its text, with the
    // matched words emphasized) instead of the date and size.
    let snippet = (!search.trim().is_empty())
        .then(|| m.ocr_text.as_deref().and_then(|t| ocr_snippet(t, search)))
        .flatten();
    let job = match snippet {
        Some(s) => snippet_job(&s, p),
        None => egui::text::LayoutJob::single_section(
            item_meta_line(m, now),
            egui::TextFormat::simple(uc::font(12.0), p.text_tertiary),
        ),
    };
    let g = uc::one_line_job(&painter, job, text_w);
    painter.galley(
        pos2(
            r.left() + 12.0,
            thumb.bottom() + 10.0 + 19.0 * theme::text_scale_now(),
        ),
        g,
        p.text_tertiary,
    );

    // Border / selection.
    if selected {
        painter.rect_stroke(
            r,
            CornerRadius::same(8),
            Stroke::new(2.0, accent),
            StrokeKind::Inside,
        );
    } else {
        // Rest: the card hairline. Hover: a stronger edge in the theme's ink colour.
        let col = if hovered {
            p.text.gamma_multiply(0.22)
        } else {
            p.stroke
        };
        painter.rect_stroke(
            r,
            CornerRadius::same(8),
            Stroke::new(1.0, col),
            StrokeKind::Inside,
        );
    }
}
