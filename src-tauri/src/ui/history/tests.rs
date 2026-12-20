//! `egui_kittest` 覆盖：空/加载/错误状态、筛选与收藏置顶、行内动作、
//! 删除确认/撤销、备注保存、键盘遍历与焦点保持。

use egui::Key;
use egui_kittest::{kittest::Queryable, Harness};

use crate::history::{HistoryEntryView, HistoryListPayload, PendingUndoPayload};
use crate::i18n;

use super::{
    history_ui, HistoryCommand, HistoryOutcome, HistoryView, IoResponse, IoService, ModeFilter,
    TimeRange,
};

const DAY_MS: u64 = 86_400_000;

struct TestState {
    view: HistoryView,
    outcomes: Vec<HistoryOutcome>,
}

fn test_fonts() -> egui::FontDefinitions {
    static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
    FONTS
        .get_or_init(|| crate::ui::fonts::font_definitions().0)
        .clone()
}

fn harness(payload: HistoryListPayload) -> Harness<'static, TestState> {
    Harness::builder()
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                let outcome = history_ui(ui, &mut state.view);
                if !outcome.is_empty() {
                    state.outcomes.push(outcome);
                }
            },
            TestState {
                view: HistoryView::from_payload(payload, 20),
                outcomes: Vec::new(),
            },
        )
}

fn entry(
    id: &str,
    created_at: u64,
    mode: Option<&str>,
    favorite: bool,
    note: &str,
) -> HistoryEntryView {
    HistoryEntryView {
        id: id.to_owned(),
        created_at,
        width: 800,
        height: 600,
        thumb_missing: true,
        image_missing: false,
        mode: mode.map(str::to_owned),
        favorite,
        note: note.to_owned(),
    }
}

fn payload(entries: Vec<HistoryEntryView>) -> HistoryListPayload {
    HistoryListPayload {
        entries,
        notice: None,
        tools_enabled: true,
        pending_undo: None,
    }
}

fn commands(state: &TestState) -> Vec<HistoryCommand> {
    state
        .outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            HistoryOutcome::Commands(commands) => Some(commands.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn now() -> u64 {
    super::now_millis()
}

#[test]
fn empty_state_is_visible_and_accessible() {
    let mut harness = harness(payload(Vec::new()));
    harness.run();
    assert!(harness.query_by_label(&i18n::t("history.empty")).is_some());
    harness.check_accessibility();
}

#[test]
fn loading_state_appears_before_the_first_index_arrives() {
    let mut harness = harness(payload(vec![entry("a", now(), Some("region"), false, "")]));
    harness.state_mut().view.loaded = false;
    harness.state_mut().view.loading = true;
    harness.step();
    harness.step();
    assert!(harness
        .query_by_label(&i18n::t("history.loading"))
        .is_some());
}

#[test]
fn notice_and_error_are_rendered_as_text_not_blank_rows() {
    let mut harness = harness(payload(vec![entry("a", now(), None, false, "")]));
    harness.state_mut().view.notice = Some("索引已损坏".into());
    harness.state_mut().view.load_error = Some("读取失败".into());
    harness.run();
    assert!(harness.query_by_label("索引已损坏").is_some());
    assert!(harness.query_by_label("读取失败").is_some());
}

#[test]
fn missing_thumbnail_and_image_explain_the_degraded_row() {
    let mut item = entry("a", now(), Some("region"), false, "");
    item.thumb_missing = true;
    item.image_missing = true;
    let mut harness = harness(payload(vec![item]));
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("history.thumb_missing"))
        .is_some());
    assert!(harness
        .query_by_label(&i18n::t("history.image_missing"))
        .is_some());
}

#[test]
fn io_service_loads_index_thumbnails_and_applies_retention() {
    use crate::capture::buffer::Frame;

    let dir = std::env::temp_dir().join(format!("cropmark-ui-history-io-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let frame = Frame {
        width: 8,
        height: 8,
        rgba: [1u8, 2, 3, 255].repeat(64),
        scale: 1.0,
    };
    crate::history::record_frame(&dir, &frame, 20, 1, Some("region"), None).unwrap();
    crate::history::record_frame(&dir, &frame, 20, 2, Some("window"), None).unwrap();
    let newest = crate::history::list_payload(&dir).entries[0].id.clone();

    let mut io = IoService::start().expect("history io thread");
    io.request_load(dir.clone(), 1);
    let payload = wait_for_load(&mut io);
    assert_eq!(payload.entries.len(), 1, "limit is applied before listing");
    assert_eq!(payload.entries[0].id, newest);

    io.request_thumb(dir.clone(), newest.clone());
    let (id, thumb) = wait_for_thumb(&mut io);
    assert_eq!(id, newest);
    let thumb = thumb.expect("thumbnail decodes");
    assert_eq!((thumb.width, thumb.height), (8, 8));
    // A removed item may return through Undo after its texture was evicted.
    assert!(io.requested_thumbs.is_empty());
    io.request_thumb(dir.clone(), newest.clone());
    assert_eq!(wait_for_thumb(&mut io).0, newest);
    let _ = std::fs::remove_dir_all(&dir);
}

fn wait_for_load(io: &mut IoService) -> HistoryListPayload {
    for _ in 0..200 {
        if let Some(IoResponse::Loaded(payload)) = io.poll().into_iter().next() {
            return *payload;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("history load did not complete");
}

fn wait_for_thumb(io: &mut IoService) -> (String, Result<crate::capture::buffer::Frame, String>) {
    for _ in 0..200 {
        if let Some(IoResponse::Thumb { id, frame }) = io.poll().into_iter().next() {
            return (id, frame);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("history thumbnail did not complete");
}

#[test]
fn favorites_are_pinned_and_filters_compose() {
    let now = now();
    let mut harness = harness(payload(vec![
        entry("old", now - 40 * DAY_MS, Some("region"), true, "keep me"),
        entry("new", now, Some("window"), false, "other"),
        entry("mid", now - 2 * DAY_MS, Some("fullscreen"), false, "keep"),
    ]));
    harness.run();

    let visible = harness.state().view.visible_entries(now);
    assert_eq!(visible[0].id, "old", "favorite must be pinned first");

    let favorites = i18n::t("history.filter.favorites");
    harness
        .get_all_by_label(&favorites)
        .next()
        .expect("favorites filter")
        .click();
    harness.run();
    assert_eq!(
        harness.state().view.visible_entries(now).len(),
        1,
        "favorites-only hides non-favorites"
    );

    // 再点一次「收藏」取消收藏筛选，时间筛选单独生效。
    let favorites = i18n::t("history.filter.favorites");
    harness
        .get_all_by_label(&favorites)
        .next()
        .expect("favorites filter")
        .click();
    let seven_days = i18n::t("history.filter.time_7d");
    harness.get_by_label(&seven_days).click();
    harness.run();
    let visible = harness.state().view.visible_entries(now);
    assert_eq!(visible.len(), 2, "40-day-old record is outside 7 days");
    assert!(visible.iter().all(|entry| entry.id != "old"));

    let window = i18n::t("history.filter.mode_window");
    harness.get_by_label(&window).click();
    harness.run();
    let visible = harness.state().view.visible_entries(now);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, "new");

    harness
        .get_by_label(&i18n::t("history.filter.clear"))
        .click();
    harness.run();
    assert_eq!(harness.state().view.time_range, TimeRange::All);
    assert_eq!(harness.state().view.mode_filter, ModeFilter::All);
    assert!(!harness.state().view.favorites_only);
}

#[test]
fn note_search_filters_rows_and_shows_empty_filter_state() {
    let now = now();
    let mut harness = harness(payload(vec![
        entry("a", now, Some("region"), false, "alpha keep"),
        entry("b", now, Some("region"), false, "beta"),
    ]));
    harness.run();

    let label = i18n::t("history.filter.note_label");
    let input = harness.get_by_label(&label);
    input.click();
    input.type_text("keep");
    harness.run();
    assert_eq!(harness.state().view.visible_entries(now).len(), 1);

    harness.state_mut().view.note_query = "no-such-note".into();
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("history.filter.empty"))
        .is_some());
}

#[test]
fn row_actions_emit_commands() {
    let mut harness = harness(payload(vec![entry("a", now(), Some("region"), false, "")]));
    harness.run();

    harness.get_by_label(&i18n::t("history.copy")).click();
    harness.get_by_label(&i18n::t("history.reedit")).click();
    harness.get_by_label(&i18n::t("history.pin")).click();
    harness
        .get_by_label(&i18n::t("preview.action.save"))
        .click();
    harness.run();

    let commands = commands(harness.state());
    assert!(commands.contains(&HistoryCommand::Copy { id: "a".into() }));
    assert!(commands.contains(&HistoryCommand::Reedit { id: "a".into() }));
    assert!(commands.contains(&HistoryCommand::Pin { id: "a".into() }));
    assert!(commands.contains(&HistoryCommand::Save { id: "a".into() }));
}

#[test]
fn favorite_and_note_edits_emit_commands() {
    let mut harness = harness(payload(vec![entry(
        "a",
        now(),
        Some("region"),
        false,
        "old",
    )]));
    harness.run();

    let favorite = i18n::t("history.favorite");
    harness
        .get_all_by_label(&favorite)
        .last()
        .expect("row favorite button")
        .click();
    harness.run();
    assert!(
        commands(harness.state()).contains(&HistoryCommand::SetFavorite {
            id: "a".into(),
            favorite: true,
        })
    );

    let note_label = i18n::t("history.note_label");
    let input = harness.get_by_label(&note_label);
    input.click();
    input.type_text(" draft");
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    let saved = commands(harness.state())
        .into_iter()
        .find_map(|command| match command {
            HistoryCommand::SetNote { id, note } => Some((id, note)),
            _ => None,
        })
        .expect("note edit should request persistence");
    assert_eq!(saved.0, "a");
    assert!(saved.1.starts_with("old"));
    assert!(saved.1.contains("draft"));
}

#[test]
fn delete_requires_confirmation_and_reports_cancel_focus() {
    let mut harness = harness(payload(vec![entry("a", now(), Some("region"), false, "")]));
    harness.run();

    harness.get_by_label(&i18n::t("history.delete")).click();
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("history.confirm_delete"))
        .is_some());
    assert!(
        harness
            .get_by_label(&i18n::t("history.cancel"))
            .is_focused(),
        "initial focus must land on the non-destructive choice"
    );

    harness
        .get_by_label(&i18n::t("history.confirm_delete_accept"))
        .click();
    harness.run();
    assert!(commands(harness.state()).contains(&HistoryCommand::Delete { id: "a".into() }));
}

#[test]
fn undo_bar_follows_pending_window_and_emits_undo() {
    let now = now();
    let mut data = payload(vec![entry("a", now, Some("region"), false, "")]);
    data.pending_undo = Some(PendingUndoPayload {
        kind: "delete".into(),
        count: 1,
        expires_at: now + 8_000,
    });
    let mut harness = harness(data);
    harness.run();
    assert!(harness
        .query_by_label_contains(&i18n::t("history.undo.action"))
        .is_some());
    harness
        .get_by_label(&i18n::t("history.undo.action"))
        .click();
    harness.run();
    assert!(commands(harness.state()).contains(&HistoryCommand::Undo));
}

#[test]
fn expired_undo_window_is_not_shown() {
    let now = now();
    let mut data = payload(vec![entry("a", now, Some("region"), false, "")]);
    data.pending_undo = Some(PendingUndoPayload {
        kind: "delete".into(),
        count: 1,
        expires_at: now.saturating_sub(1),
    });
    let mut harness = harness(data);
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("history.undo.action"))
        .is_none());
}

#[test]
fn keyboard_traversal_selects_rows_and_keeps_focus_across_rerender() {
    let now = now();
    let mut harness = harness(payload(vec![
        entry("a", now, Some("region"), false, ""),
        entry("b", now - 1_000, Some("window"), false, ""),
    ]));
    harness.run();

    let first = harness.state().view.focused;
    harness.key_press(Key::Tab);
    harness.run();
    let second = harness.state().view.focused;
    assert!(second.is_some(), "Tab should focus a control");
    assert_ne!(first, second, "Tab order should move");

    harness.key_press(Key::Tab);
    harness.run();
    let stable = harness.state().view.focused;
    assert!(stable.is_some(), "second Tab should focus a row control");
    harness.run();
    assert_eq!(
        harness.state().view.focused,
        stable,
        "focus must survive a rerender with stable widget ids"
    );

    // 文本搜索框获得焦点时方向键留给输入；Esc 退出输入后再遍历列表。
    harness.key_press(Key::Escape);
    harness.run();
    harness.key_press(Key::ArrowDown);
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("a"));
    harness.key_press(Key::ArrowDown);
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("b"));

    let focused = harness.state().view.focused;
    harness.run();
    assert_eq!(
        harness.state().view.focused,
        focused,
        "focus must survive a rerender with stable widget ids"
    );
    harness.check_accessibility();
}
