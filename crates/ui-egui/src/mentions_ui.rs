//! The window's side of comment @mentions ([`crate::mentions`]): ids for mentioning comments,
//! the page's answers each frame, the `@` picker on a comment field, and the Comments pane's
//! "can't open this file" prompts.

use egui::{Key, Modifiers};
use gridcraft_engine::model::Mention;
use serde_json::{Value as Json, json};

use crate::mentions::{
    MentionIn, MentionOut, NOT_EMAILED_TEXT, NOT_TOLD_TEXT, PickKey, SEND_FAILED_TEXT, SHARE_FAILED_TEXT, SharePrompt, Told, anchor_entry,
    error_text, find_entry, new_mentions,
};
use crate::{Notice, NoticeKind, SheetApp};

/// The prompt for people who cannot open the file yet.
pub const CANT_OPEN_TEXT: &str = "{name} can't open this file.";
pub const SHARE_AND_MENTION: &str = "Share and mention";
pub const CANCEL: &str = "Cancel";
/// A picker row for someone who cannot open the file yet.
pub const NO_ACCESS_YET: &str = "can't open this file yet";
/// How long a `focusComment` waits for its comment (a live room joins first), in seconds.
const FOCUS_WAIT_SECS: f64 = 60.0;

/// The sentences for an answer: each person not reached (`template` names them and says why),
/// and each person notified without the email.
fn told_notices(lang: crate::i18n::Language, told: &Told, template: &str) -> Vec<String> {
    let mut out: Vec<String> = told.not_told.iter().map(|(name, why)| lang.tr_fill(template, &[("name", name), ("error", lang.tr(why))])).collect();
    out.extend(told.not_emailed.iter().map(|name| lang.tr_fill(NOT_EMAILED_TEXT, &[("name", name)])));
    out
}

fn now() -> f64 {
    crate::now_ms() / 1000.0
}

impl SheetApp {
    /// For a comment command with `mentions`: gives the entry its id now (the one it has, or a
    /// new one) and says which mentions are new, for [`crate::mentions::Outbox::expect`].
    pub(crate) fn prepare_mentions(&self, id: &str, mut params: Json) -> (Json, Option<(u64, String, Vec<Mention>)>) {
        let reply = match id {
            "review.newComment" => false,
            "review.replyComment" => true,
            _ => return (params, None),
        };
        if params.get("mentions").and_then(Json::as_array).is_none_or(Vec::is_empty) {
            return (params, None);
        }
        let Some(doc) = self.session.active() else { return (params, None) };
        let cell_text = params.get("cell").and_then(Json::as_str).unwrap_or_default();
        let (sheet_name, cell_ref) = match cell_text.rsplit_once('!') {
            Some((s, c)) => (Some(s.trim_matches('\'').to_owned()), c),
            None => (params.get("sheet").and_then(Json::as_str).map(str::to_owned), cell_text),
        };
        let sheet = match sheet_name {
            Some(name) => doc.wb.sheets.iter().find(|s| s.name.eq_ignore_ascii_case(&name)).map(|s| &**s),
            None => doc.wb.active(),
        };
        let cell = gridcraft_engine::core::RangeRef::parse(cell_ref).map_or(doc.selection.active, |r| r.start);
        let existing = sheet.and_then(|s| s.comments.get(&cell)).filter(|c| c.threaded);
        let given = params.get("id").and_then(Json::as_str).filter(|i| gridcraft_engine::model::is_entry_id(i)).map(str::to_owned);
        let (entry, before) = match (reply, existing) {
            (false, Some(c)) => (c.entry_id(0).map(str::to_owned).or(given), c.entry_mentions(0).to_vec()),
            _ => (given, Vec::new()),
        };
        let author = self.session.prefs.user_name.clone();
        let text = params.get("text").and_then(Json::as_str).unwrap_or_default().to_owned();
        let entry = entry.unwrap_or_else(|| gridcraft_engine::model::new_entry_id(&author, &text, usize::from(reply)));
        if let Some(m) = params.as_object_mut() {
            m.insert("id".into(), json!(entry));
        }
        let new = new_mentions(&params, &before);
        let served = self.services.mentions.as_ref().is_some_and(|h| h.serves(doc.uid));
        let expect = (served && !new.is_empty()).then_some((doc.uid, entry, new));
        (params, expect)
    }

    /// Each frame: the page's answers, the mentions now due, and a comment the page asked to show.
    pub(crate) fn mentions_frame(&mut self, ctx: &egui::Context) {
        let Some(host) = self.services.mentions.as_ref() else { return };
        let arrived = std::mem::take(&mut *host.inbox.lock().unwrap_or_else(|e| e.into_inner()));
        let now = now();
        let lang = self.ui.language;
        let mut notices = Vec::new();
        let mut show_pane = false;
        let m = self.mentions.get_mut();
        for message in arrived {
            match message {
                MentionIn::Host { mentions, focus_comment } => {
                    m.enabled = mentions;
                    m.host_focus(focus_comment, now);
                }
                MentionIn::SearchResult { id, people } => m.picker.answer(&id, people),
                MentionIn::SearchFailed { id } => m.picker.answer(&id, Vec::new()),
                MentionIn::SendResult { id, sent, need_share, skipped } => {
                    let told = m.answer_send(&id, &sent, need_share, skipped);
                    show_pane |= told.prompt;
                    notices.extend(told_notices(lang, &told, NOT_TOLD_TEXT));
                }
                MentionIn::ShareResult { id, sent, failed } => {
                    let told = m.answer_share(&id, &sent, failed);
                    notices.extend(told_notices(lang, &told, SHARE_FAILED_TEXT));
                }
                // Not retried: the person is told plainly that nobody was reached.
                MentionIn::SendFailed { id, error } | MentionIn::ShareFailed { id, error } => {
                    if m.answered(&id) {
                        notices.push(lang.tr_fill(SEND_FAILED_TEXT, &[("error", lang.tr(error_text(&error)))]));
                    }
                }
            }
        }
        // Mentions whose comment is committed now: at once on a window of its own, after the
        // room confirmed the step in a live one.
        if m.outbox.waiting() {
            let docs = self.session.documents();
            let wb = |doc: u64| docs.iter().find(|d| d.uid == doc).map(|d| &*d.wb);
            let live = &self.live;
            let committed = |doc: u64| live.as_ref().is_none_or(|lu| lu.committed(doc));
            let due = m.outbox.due(wb, committed, now);
            for out in m.sends(due) {
                if let Err(e) = (host.post)(&out) {
                    log::warn!("mention not handed to the page: {e}");
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        // The picker's pause runs on the frame clock its field reads.
        if let Some(wait) = m.picker.due_in(ctx.input(|i| i.time)).filter(|_| m.enabled) {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait.max(0.01)));
        }
        let focus = m.focus.clone();
        // Every person not reached is named, in one notice.
        if !notices.is_empty() {
            self.notice = Some(Notice { text: notices.join(" "), kind: NoticeKind::Warning, action: None });
        }
        if show_pane && !self.session.comments_pane {
            let _ = self.run("review.showComments", json!({"on": true}));
        }
        if let Some((anchor, since)) = focus {
            self.focus_comment(&anchor, since, now);
        }
    }

    /// The page's `focusComment`: once the comment is there, its sheet and cell are selected and
    /// the Comments pane shows it.
    fn focus_comment(&mut self, anchor: &str, since: f64, now: f64) {
        let Some(entry) = anchor_entry(anchor).map(str::to_owned) else {
            self.mentions.get_mut().focus = None;
            return;
        };
        let found = self.session.active().and_then(|d| find_entry(&d.wb, &entry));
        let Some((sheet, cell, _)) = found else {
            if now - since > FOCUS_WAIT_SECS {
                self.mentions.get_mut().focus = None;
            }
            return;
        };
        let m = self.mentions.get_mut();
        m.focus = None;
        m.shown = Some(entry);
        m.scroll = true;
        let _ = self.run("sheet.activate", json!({"sheet": sheet}));
        let _ = self.run("selection.set", json!({"cell": cell.a1()}));
        self.grid.ensure_visible = true;
        if !self.session.comments_pane {
            let _ = self.run("review.showComments", json!({"on": true}));
        }
    }

    /// The prompts for people who cannot open the file yet, at the top of the Comments pane.
    pub(crate) fn mention_prompts(&mut self, ui: &mut egui::Ui) {
        let prompts = self.mentions.get_mut().prompts.clone();
        if prompts.is_empty() {
            return;
        }
        let lang = self.ui.language;
        let t = crate::theme::Tokens::get(ui.ctx());
        let mut answer: Option<(usize, bool)> = None;
        for (i, p) in prompts.iter().enumerate() {
            egui::Frame::NONE.fill(t.menu_bg).corner_radius(6.0).inner_margin(8.0).stroke(egui::Stroke::new(1.0, t.accent)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                let names: Vec<&str> = p.people.iter().map(|m| m.label.as_str()).collect();
                ui.label(lang.tr_fill(CANT_OPEN_TEXT, &[("name", &names.join(", "))]));
                ui.horizontal(|ui| {
                    if ui.button(lang.tr(SHARE_AND_MENTION)).clicked() {
                        answer = Some((i, true));
                    }
                    if ui.button(lang.tr(CANCEL)).clicked() {
                        answer = Some((i, false));
                    }
                });
            });
            ui.add_space(6.0);
        }
        if let Some((i, share)) = answer {
            self.answer_prompt(i, share);
        }
    }

    /// The person answered prompt `i`: Share and mention shares, then sends; Cancel keeps the
    /// comment and tells nobody.
    pub(crate) fn answer_prompt(&mut self, i: usize, share: bool) {
        let m = self.mentions.get_mut();
        if i >= m.prompts.len() {
            return;
        }
        let prompt: SharePrompt = m.prompts.remove(i);
        if !share {
            return;
        }
        let out = m.share(&prompt);
        if let Some(host) = self.services.mentions.as_ref()
            && let Err(e) = (host.post)(&out)
        {
            m.answered(match &out {
                MentionOut::Share(r) | MentionOut::Send(r) => &r.id,
                MentionOut::Search { id, .. } => id,
            });
            log::warn!("mention share not handed to the page: {e}");
            let lang = self.ui.language;
            let text = lang.tr_fill(SEND_FAILED_TEXT, &[("error", lang.tr(error_text("unavailable")))]);
            self.notice = Some(Notice { text, kind: NoticeKind::Warning, action: None });
        }
    }
}

/// A comment text field with the `@` picker when the page offers mentions. `field` names the
/// field; `chosen` is the comment's mention list, which a taken row adds to.
pub(crate) fn mention_text(
    app: &SheetApp,
    ui: &mut egui::Ui,
    field: &str,
    text: &mut String,
    chosen: &mut Vec<Mention>,
    multiline: bool,
    edit: impl FnOnce(egui::TextEdit<'_>) -> egui::TextEdit<'_>,
) -> egui::Response {
    let id = egui::Id::unique(("gridcraft.mention", field));
    let served = app.services.mentions.as_ref().is_some_and(|h| app.session.active().is_some_and(|d| h.serves(d.uid)));
    let enabled = served && app.mentions.borrow().enabled;
    if !enabled {
        return ui.add(edit(field_of(text, multiline).id(id)));
    }
    let focused = ui.memory(|m| m.has_focus(id));
    let mut taken: Option<crate::mentions::Person> = None;
    {
        let mut m = app.mentions.borrow_mut();
        // Escape: egui drops the field's focus before it is drawn, so the open rows alone say the
        // key is the picker's; it closes them, not the dialog, and the field keeps the focus.
        if m.picker.field == field && m.picker.open() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            m.picker.key(PickKey::Close);
            ui.memory_mut(|mem| mem.request_focus(id));
        }
        if focused && m.picker.field == field && m.picker.open() {
            // The picker takes the keys before the field moves its caret or adds a line.
            let pressed = |k: Key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
            let key = if pressed(Key::ArrowDown) {
                Some(PickKey::Down)
            } else if pressed(Key::ArrowUp) {
                Some(PickKey::Up)
            } else if pressed(Key::Enter) || pressed(Key::Tab) {
                Some(PickKey::Choose)
            } else {
                None
            };
            if let Some(k) = key {
                taken = m.picker.key(k);
            }
        }
    }
    let r = ui.add(edit(field_of(text, multiline).id(id)));
    let lang = crate::i18n::current(ui.ctx());
    // The rows, under the field; a click takes one. They stay while the field is left for them
    // (a click on a row takes the focus first), and close on a click anywhere else.
    let shown = {
        let m = app.mentions.borrow();
        (m.picker.field == field && m.picker.open()).then(|| (m.picker.rows.clone(), m.picker.highlight))
    };
    if let Some((rows, highlight)) = shown {
        let area = egui::Area::new(id.with("rows")).order(egui::Order::Foreground).fixed_pos(r.rect.left_bottom()).show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_min_width(r.rect.width().min(320.0));
                for (i, p) in rows.iter().enumerate() {
                    let mut label = format!("{}  ·  {}", p.mention.label, p.detail);
                    if !p.access {
                        label = format!("{label}  ·  {}", lang.tr(NO_ACCESS_YET));
                    }
                    if ui.selectable_label(i == highlight, label).clicked() {
                        taken = Some(p.clone());
                    }
                }
            });
        });
        let elsewhere = ui.input(|i| i.pointer.any_pressed()) && !area.response.contains_pointer() && !r.contains_pointer();
        if taken.is_none() && elsewhere {
            app.mentions.borrow_mut().picker.key(PickKey::Close);
        }
    }
    let caret = egui::TextEdit::load_state(ui.ctx(), id).and_then(|s| s.cursor.char_range()).map(|c| -> usize { c.primary.index.into() });
    let mut m = app.mentions.borrow_mut();
    if let Some(person) = taken {
        let typed = m.picker.at + 1 + m.picker.query.chars().count();
        let (new_text, at) = m.picker.take(text, caret.unwrap_or(typed).max(typed), &person);
        *text = new_text;
        if !chosen.iter().any(|c| c.key() == person.mention.key()) {
            chosen.push(person.mention);
        }
        let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
        state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(at))));
        state.store(ui.ctx(), id);
        ui.memory_mut(|mem| mem.request_focus(id));
        return r;
    }
    if r.has_focus()
        && let Some(caret) = caret
    {
        if m.picker.field != field {
            m.picker.for_field(field);
        }
        let out = m.picker.update(text, caret, ui.input(|i| i.time));
        if let (Some(out), Some(host)) = (out, app.services.mentions.as_ref())
            && let Err(e) = (host.post)(&out)
        {
            log::warn!("mention search not handed to the page: {e}");
        }
    }
    r
}

fn field_of(text: &mut String, multiline: bool) -> egui::TextEdit<'_> {
    if multiline { egui::TextEdit::multiline(text) } else { egui::TextEdit::singleline(text) }
}
