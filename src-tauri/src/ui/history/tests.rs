//! `egui_kittest` 覆盖：空/加载/错误状态、顶栏胶囊筛选与收藏置顶、画廊卡片悬停快捷条、
//! 详情抽屉与内联备注、删除确认/撤销、视口按需缩略图加载、64 条 LRU 缓存、过滤结果缓存、
//! 嵌入模式、键盘遍历与无障碍检查。

use egui::Key;
use egui_kittest::{kittest::Queryable, Harness};

use crate::history::{HistoryEntryView, HistoryListPayload, PendingUndoPayload};
use crate::i18n;

use super::{
    history_content_ui, history_ui, HistoryCommand, HistoryOutcome, HistoryView, IoResponse,
    IoService, ModeFilter, TimeRange, THUMB_CACHE_CAPACITY,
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
        .with_size(egui::vec2(960.0, 640.0))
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

fn embedded_harness(payload: HistoryListPayload) -> Harness<'static, TestState> {
    Harness::builder()
        .with_size(egui::vec2(960.0, 640.0))
        .with_context_setup(|context| context.set_fonts(test_fonts()))
        .build_ui_state(
            |ui, state: &mut TestState| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let outcome = history_content_ui(ui, &mut state.view, true);
                    if !outcome.is_empty() {
                        state.outcomes.push(outcome);
                    }
                });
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
        file_size: Some(64_000),
        ocr_text: None,
        ocr_indexed: false,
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
        if let Some(IoResponse::Loaded { payload, .. }) = io.poll().into_iter().next() {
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

    let favorites_pill = i18n::t("history.filter.favorites");
    assert!(
        harness
            .query_by_label(&format!("{favorites_pill} (1)"))
            .is_none(),
        "favorites filter pill must not show nested count badge"
    );
    harness
        .get_by_role_and_label(egui::accesskit::Role::RadioButton, &favorites_pill)
        .click();
    harness.run();
    assert_eq!(
        harness.state().view.visible_entries(now).len(),
        1,
        "favorites-only hides non-favorites"
    );

    // 再点一次「收藏」取消收藏筛选，通过紧凑时间下拉启用 7 天筛选。
    harness
        .get_by_role_and_label(egui::accesskit::Role::RadioButton, &favorites_pill)
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("history.filter.time_label"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("history.filter.time_7d"))
        .click();
    harness.run();
    let visible = harness.state().view.visible_entries(now);
    assert_eq!(visible.len(), 2, "40-day-old record is outside 7 days");
    assert!(visible.iter().all(|entry| entry.id != "old"));

    harness
        .get_by_label(&i18n::t("history.filter.mode_label"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("history.filter.mode_window"))
        .click();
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
    harness.state_mut().view.selected = Some("a".into());
    harness.run();

    harness.get_by_label(&i18n::t("history.copy")).click();
    harness
        .get_all_by_label(&i18n::t("history.reedit"))
        .last()
        .expect("reedit button")
        .click();
    harness.get_by_label(&i18n::t("history.pin")).click();
    harness
        .get_by_label(&i18n::t("history.detail.save"))
        .click();
    harness.run();

    let commands = commands(harness.state());
    assert!(commands.contains(&HistoryCommand::Copy { id: "a".into() }));
    assert!(commands.contains(&HistoryCommand::Reedit { id: "a".into() }));
    assert!(commands.contains(&HistoryCommand::Pin { id: "a".into() }));
    assert!(commands.contains(&HistoryCommand::Save { id: "a".into() }));
}

#[test]
fn hover_quick_action_bar_emits_commands_from_gallery_card() {
    let mut harness = harness(payload(vec![entry(
        "a",
        now(),
        Some("region"),
        false,
        "hover target",
    )]));
    harness.run();

    // 悬停到卡片上唤出底部快捷条，无需先打开详情抽屉即可执行复制/贴图/标星。
    let card = harness.get_by_label_contains("hover target");
    card.hover();
    harness.run();

    harness.get_by_label(&i18n::t("history.copy")).click();
    harness.get_by_label(&i18n::t("history.pin")).click();
    harness
        .get_by_role_and_label(egui::accesskit::Role::Button, &i18n::t("history.favorite"))
        .click();
    harness.run();

    let emitted = commands(harness.state());
    assert!(emitted.contains(&HistoryCommand::Copy { id: "a".into() }));
    assert!(emitted.contains(&HistoryCommand::Pin { id: "a".into() }));
    assert!(emitted.contains(&HistoryCommand::SetFavorite {
        id: "a".into(),
        favorite: true,
    }));
}

#[test]
fn detail_drawer_opens_on_card_click_and_supports_shortcut_copy_and_close() {
    let mut harness = harness(payload(vec![entry(
        "a",
        now(),
        Some("window"),
        false,
        "detail note",
    )]));
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("history.detail.title"))
        .is_none());

    harness.get_by_label_contains("detail note").click();
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("a"));
    assert!(harness
        .query_by_label(&i18n::t("history.detail.title"))
        .is_some());
    assert!(harness
        .query_by_label(&i18n::t("history.detail.resolution"))
        .is_some());
    harness.check_accessibility();

    // Ctrl/Cmd + C 在选中条目时直接复制。
    harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::C);
    harness.run();
    assert!(commands(harness.state()).contains(&HistoryCommand::Copy { id: "a".into() }));

    // 关闭详情抽屉按钮收起抽屉，不关闭窗口。
    harness
        .get_by_label(&i18n::t("history.detail.close"))
        .click();
    harness.run();
    assert!(harness.state().view.selected.is_none());
    assert!(harness
        .query_by_label(&i18n::t("history.detail.title"))
        .is_none());
    assert!(!harness
        .state()
        .outcomes
        .contains(&HistoryOutcome::Close));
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
    harness.state_mut().view.selected = Some("a".into());
    harness.run();

    let favorite = i18n::t("history.favorite");
    harness
        .get_all_by_label(&favorite)
        .last()
        .expect("detail favorite button")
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
    harness.state_mut().view.selected = Some("a".into());
    harness.run();

    harness
        .get_by_label(&i18n::t("history.detail.more"))
        .click();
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
    assert!(stable.is_some(), "second Tab should focus a control");
    harness.run();
    assert_eq!(
        harness.state().view.focused,
        stable,
        "focus must survive a rerender with stable widget ids"
    );

    // 文本搜索框获得焦点时方向键留给输入；Esc 退出输入后再遍历画廊。
    harness.key_press(Key::Escape);
    harness.run();
    harness.key_press(Key::ArrowRight);
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("a"));
    harness.key_press(Key::ArrowRight);
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("b"));
    harness.key_press(Key::ArrowLeft);
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("a"));

    let focused = harness.state().view.focused;
    harness.run();
    assert_eq!(
        harness.state().view.focused,
        focused,
        "focus must survive a rerender with stable widget ids"
    );
    harness.check_accessibility();
}

#[test]
fn viewport_culling_only_requests_thumbnails_near_visible_area() {
    let now = now();
    let entries: Vec<_> = (0..120)
        .map(|i| {
            let mut item = entry(
                &format!("item-{i:03}"),
                now - i as u64 * 1_000,
                Some("region"),
                false,
                "",
            );
            item.thumb_missing = false;
            item
        })
        .collect();
    let mut harness = harness(payload(entries));
    harness.step();
    harness.step();

    let requested = harness.state().view.requested_thumbnails();
    assert!(
        !requested.is_empty(),
        "visible top rows must request thumbnails"
    );
    assert!(
        requested.contains("item-000"),
        "first visible item should be requested"
    );
    assert!(
        requested.len() < 40,
        "offscreen rows far below viewport must not be requested (got {})",
        requested.len()
    );
    assert!(
        !requested.contains("item-119"),
        "bottom offscreen item should stay unrequested until scrolled into view"
    );
}

#[test]
fn lru_thumbnail_cache_caps_ready_textures_at_64_and_preserves_recently_used() {
    let ctx = egui::Context::default();
    let now = now();
    let entries: Vec<_> = (0..72)
        .map(|i| entry(&format!("t-{i:02}"), now - i as u64, Some("region"), false, ""))
        .collect();
    let mut view = HistoryView::from_payload(payload(entries), 100);
    view.selected = Some("t-01".into());

    for i in 0..64 {
        view.insert_test_thumb(&ctx, &format!("t-{i:02}"));
    }
    assert_eq!(view.thumbs.ready_len(), THUMB_CACHE_CAPACITY);

    // 访问最老的 t-00 刷新其 LRU 活跃度，使其免于被淘汰。
    assert!(view.thumbs.get_and_touch("t-00").is_some());

    // 再插入 6 条新缩略图，总数应始终不超过 64，且 t-00（刚访问）与 t-01（当前选中）保留。
    for i in 64..70 {
        view.insert_test_thumb(&ctx, &format!("t-{i:02}"));
    }
    assert_eq!(view.thumbs.ready_len(), THUMB_CACHE_CAPACITY);
    assert!(view.thumbs.has_ready("t-00"), "recently touched thumb stays");
    assert!(view.thumbs.has_ready("t-01"), "selected thumb stays pinned");
    assert!(
        !view.thumbs.has_ready("t-02"),
        "oldest untouched thumb must be evicted"
    );

    view.release_thumbnails();
    assert_eq!(view.thumbs.ready_len(), 0);
}

#[test]
fn filter_cache_avoids_rebuilding_on_unchanged_frames_and_invalidates_on_change() {
    let now = now();
    let mut harness = harness(payload(vec![
        entry("a", now, Some("region"), true, "alpha"),
        entry("b", now - 1_000, Some("window"), false, "beta"),
    ]));
    harness.step();
    let after_first = harness.state().view.filter_cache_rebuilds();
    assert_eq!(after_first, 1);

    harness.step();
    harness.step();
    assert_eq!(
        harness.state().view.filter_cache_rebuilds(),
        after_first,
        "repeated frames with identical filters must hit cache"
    );

    harness.state_mut().view.favorites_only = true;
    harness.step();
    assert_eq!(harness.state().view.filter_cache_rebuilds(), after_first + 1);

    harness.state_mut().view.note_query = "alpha".into();
    harness.step();
    assert_eq!(harness.state().view.filter_cache_rebuilds(), after_first + 2);
}

#[test]
fn cached_groups_roll_over_at_local_midnight_and_reuse_unchanged_results() {
    let now = now();
    let mut view = HistoryView::from_payload(
        payload(vec![entry("a", now, Some("region"), false, "")]),
        20,
    );
    view.ensure_filtered_cache(now);
    let groups = view.filtered_cache.groups.clone();
    assert_eq!(groups[0].0, "history.group.today");
    view.ensure_filtered_cache(now);
    assert!(std::sync::Arc::ptr_eq(&groups, &view.filtered_cache.groups));
    let tomorrow = (1..=26)
        .map(|hours| now + hours * 3_600_000)
        .find(|&stamp| {
            super::filter_time_bucket(TimeRange::All, stamp)
                != super::filter_time_bucket(TimeRange::All, now)
        })
        .expect("next local day");
    view.ensure_filtered_cache(tomorrow);
    assert_eq!(view.filtered_cache.groups[0].0, "history.group.yesterday");
}

#[test]
fn embedded_mode_hides_standalone_close_and_keeps_escape_local() {
    let mut harness = embedded_harness(payload(vec![entry(
        "a",
        now(),
        Some("region"),
        false,
        "embedded",
    )]));
    harness.run();
    assert!(
        harness.query_by_label(&i18n::t("history.close")).is_none(),
        "embedded history must not render standalone close button"
    );
    harness.key_press(Key::Escape);
    harness.run();
    assert!(
        !harness.state().outcomes.contains(&HistoryOutcome::Close),
        "Escape in embedded mode must not close the host window"
    );
    harness.check_accessibility();
}

#[test]
fn save_shortcut_respects_selection_text_focus_and_missing_files() {
    let mut missing = entry("missing", now(), Some("region"), false, "offline");
    missing.image_missing = true;
    let mut harness = harness(payload(vec![
        entry("ok", now(), Some("region"), false, "alpha"),
        missing,
    ]));
    harness.state_mut().view.selected = Some("ok".into());
    harness.run();
    harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::S);
    harness.run();
    assert_eq!(
        commands(harness.state()),
        [HistoryCommand::Save { id: "ok".into() }]
    );
    harness.state_mut().outcomes.clear();
    harness
        .get_by_label(&i18n::t("history.filter.note_label"))
        .click();
    harness.run();
    harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::S);
    harness.run();
    assert!(commands(harness.state()).is_empty());
    harness.key_press(Key::Escape);
    harness.run();
    harness.state_mut().view.selected = Some("missing".into());
    harness.run();
    harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::S);
    harness.run();
    assert!(commands(harness.state()).is_empty());
}

#[test]
fn compact_filter_escape_keeps_the_selected_image() {
    let mut harness = embedded_harness(payload(vec![entry(
        "a",
        now(),
        Some("region"),
        false,
        "alpha",
    )]));
    harness.set_size(egui::vec2(570.0, 500.0));
    harness.state_mut().view.selected = Some("a".into());
    harness.run();
    harness
        .get_by_label(&i18n::t("history.filter.time_label"))
        .click();
    harness.run();
    assert!(egui::Popup::is_any_open(&harness.ctx));
    harness.key_press(Key::Escape);
    harness.run();
    assert!(!egui::Popup::is_any_open(&harness.ctx));
    assert_eq!(harness.state().view.selected.as_deref(), Some("a"));
    harness
        .get_by_label(&i18n::t("history.filter.mode_label"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("history.filter.mode_window"))
        .click();
    harness.run();
    assert_eq!(harness.state().view.mode_filter, ModeFilter::Window);
    assert!(harness.state().view.selected.is_none());
}

#[test]
fn filtered_out_selection_does_not_copy_or_swallow_escape() {
    let now = now();
    let mut harness = harness(payload(vec![
        entry("a", now, Some("region"), false, "alpha"),
        entry("b", now - 1_000, Some("window"), false, "beta"),
    ]));
    harness.state_mut().view.selected = Some("a".into());
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("a"));

    // 切换筛选条件隐藏条目 "a"，仅保留 "b" 可见。
    harness.state_mut().view.mode_filter = ModeFilter::Window;
    harness.run();
    assert!(
        harness.state().view.selected.is_none(),
        "selection filtered out of visible set must be cleared"
    );

    // Ctrl/Cmd + C 不得复制已被筛选隐藏的条目 "a"。
    harness.key_press_modifiers(egui::Modifiers::COMMAND, Key::C);
    harness.run();
    assert!(
        !commands(harness.state()).contains(&HistoryCommand::Copy { id: "a".into() }),
        "Ctrl+C must not copy a filtered-out entry"
    );

    // 独立模式下按 Escape 应直接关闭窗口，而不是静默消费。
    harness.key_press(Key::Escape);
    harness.run();
    assert!(
        harness.state().outcomes.contains(&HistoryOutcome::Close),
        "Escape must close standalone window when no visible selection remains"
    );
}

#[test]
fn poll_io_ignores_late_thumbnail_for_deleted_entry() {
    let ctx = egui::Context::default();
    let now = now();
    let mut view = HistoryView::from_payload(
        payload(vec![entry("alive", now, Some("region"), false, "")]),
        20,
    );
    let (req_tx, _req_rx) = std::sync::mpsc::channel();
    let (resp_tx, resp_rx) = std::sync::mpsc::channel();
    view.io = Some(IoService {
        requests: req_tx,
        responses: resp_rx,
        loading: false,
        requested_thumbs: std::collections::HashSet::new(),
        requested_full: None,
    });

    let frame = crate::capture::buffer::Frame {
        width: 4,
        height: 4,
        rgba: [10u8, 20, 30, 255].repeat(16),
        scale: 1.0,
    };
    resp_tx
        .send(IoResponse::Thumb {
            id: "deleted-item".into(),
            frame: Ok(frame.clone()),
        })
        .unwrap();
    resp_tx
        .send(IoResponse::Thumb {
            id: "alive".into(),
            frame: Ok(frame),
        })
        .unwrap();

    view.poll_io(&ctx);
    assert!(
        !view.thumbs.has_ready("deleted-item"),
        "late thumbnail for deleted item must not be cached"
    );
    assert!(
        view.thumbs.has_ready("alive"),
        "thumbnail for existing item must still be cached"
    );
    assert_eq!(view.thumbs.ready_len(), 1);
}

#[test]
fn vertical_arrow_navigation_respects_group_row_boundaries() {
    let now = now();
    // 1 条收藏（独自占满「收藏」分组第 1 行），其下「今天」分组有 3 条（第 2 行）。
    let mut harness = harness(payload(vec![
        entry("fav-0", now - 5_000, Some("region"), true, "fav"),
        entry("day-0", now, Some("region"), false, "d0"),
        entry("day-1", now - 1_000, Some("region"), false, "d1"),
        entry("day-2", now - 2_000, Some("region"), false, "d2"),
    ]));
    harness.state_mut().view.selected = Some("fav-0".into());
    harness.run();
    assert!(
        harness.state().view.last_columns >= 2,
        "test requires multi-column grid layout"
    );

    // 从单条收藏行按 ArrowDown 应落到下一组第 1 列（day-0），而非跳过 day-0/day-1。
    harness.key_press(Key::ArrowDown);
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("day-0"));

    // 向右移到 day-1 后按 ArrowUp 应回到上一组末列（fav-0）。
    harness.key_press(Key::ArrowRight);
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("day-1"));

    harness.key_press(Key::ArrowUp);
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("fav-0"));
}

#[test]
fn note_editor_ignores_enter_while_ime_is_composing() {
    use egui::{Event, ImeEvent};

    let now = now();
    let mut harness = harness(payload(vec![entry("a", now, Some("region"), false, "")]));
    harness.state_mut().view.selected = Some("a".into());
    harness.run();

    let note_label = i18n::t("history.note_label");
    harness.get_by_label(&note_label).click();
    harness.step();

    // 进入 IME 预编辑。
    harness.input_mut().events.push(Event::Ime(ImeEvent::Preedit {
        text: "beizhu".into(),
        active_range_chars: None,
    }));
    harness.step();
    assert!(harness.state().view.note_ime_composing);

    // 跨帧组合态下按 Enter：不得提前提交或失焦。
    harness.key_press(Key::Enter);
    harness.step();
    assert!(
        commands(harness.state()).is_empty(),
        "Enter during IME composition must not emit SetNote"
    );

    // Commit 同帧带 Enter：写入文字但该 Enter 仍属于选词确认，不立即结束编辑。
    harness
        .input_mut()
        .events
        .push(Event::Ime(ImeEvent::Commit("备注".into())));
    harness.input_mut().events.push(Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();
    assert!(
        commands(harness.state()).is_empty(),
        "Enter on Commit frame must not prematurely submit note"
    );
    assert!(!harness.state().view.note_ime_composing);

    // 组合态结束后再按 Enter：正常提交保存备注。
    harness.key_press(Key::Enter);
    harness.step();
    assert!(commands(harness.state()).contains(&HistoryCommand::SetNote {
        id: "a".into(),
        note: "备注".into(),
    }));
}

#[test]
fn note_ime_composing_resets_when_switching_selected_entry_or_deselecting() {
    use egui::{Event, ImeEvent};

    let now = now();
    let mut harness = harness(payload(vec![
        entry("a", now, Some("region"), false, ""),
        entry("b", now - 1_000, Some("region"), false, ""),
    ]));
    harness.state_mut().view.selected = Some("a".into());
    harness.run();

    let note_label = i18n::t("history.note_label");
    harness.get_by_label(&note_label).click();
    harness.step();

    // 在条目 a 备注框进入 IME 预编辑，不发送 Commit / 空 Preedit。
    harness.input_mut().events.push(Event::Ime(ImeEvent::Preedit {
        text: "beizhu".into(),
        active_range_chars: None,
    }));
    harness.step();
    assert!(harness.state().view.note_ime_composing);

    // 切换选中条目到 b：组合态必须立即复位，不得沿用到条目 b。
    harness.state_mut().view.selected = Some("b".into());
    harness.step();
    assert!(
        !harness.state().view.note_ime_composing,
        "switching selected entry must reset note_ime_composing"
    );

    // 编辑条目 b 备注并按 Enter：能正常保存 SetNote。
    let note_b = harness.get_by_label(&note_label);
    note_b.click();
    note_b.type_text("second");
    harness.step();
    harness.key_press(Key::Enter);
    harness.step();
    assert!(commands(harness.state()).contains(&HistoryCommand::SetNote {
        id: "b".into(),
        note: "second".into(),
    }));

    // 再次进入预编辑后取消选中（selected = None）：即使备注框不再渲染也应复位。
    harness.get_by_label(&note_label).click();
    harness.step();
    harness.input_mut().events.push(Event::Ime(ImeEvent::Preedit {
        text: "zhongwen".into(),
        active_range_chars: None,
    }));
    harness.step();
    assert!(harness.state().view.note_ime_composing);

    harness.state_mut().view.selected = None;
    harness.step();
    assert!(
        !harness.state().view.note_ime_composing,
        "deselecting entry must reset note_ime_composing"
    );
}

#[test]
fn note_ime_composing_resets_when_focus_moves_to_another_control() {
    use egui::{Event, ImeEvent};

    let now = now();
    let mut harness = harness(payload(vec![entry("a", now, Some("region"), false, "")]));
    harness.state_mut().view.selected = Some("a".into());
    harness.run();

    let note_label = i18n::t("history.note_label");
    let note_input = harness.get_by_label(&note_label);
    note_input.click();
    note_input.type_text("draft");
    harness.step();

    // 进入 IME 预编辑，不发送 Commit / 空 Preedit。
    harness.input_mut().events.push(Event::Ime(ImeEvent::Preedit {
        text: "beizhu".into(),
        active_range_chars: None,
    }));
    harness.step();
    assert!(harness.state().view.note_ime_composing);

    // 点击顶部搜索框移走焦点：不得抢回焦点，组合态复位且能保存已输入草稿。
    let search_label = i18n::t("history.filter.note_label");
    harness.get_by_label(&search_label).click();
    harness.step();
    assert!(
        !harness.state().view.note_ime_composing,
        "moving focus to search box must reset note_ime_composing"
    );
    let saved_on_blur = commands(harness.state()).into_iter().find_map(|cmd| match cmd {
        HistoryCommand::SetNote { id, note } if id == "a" => Some(note),
        _ => None,
    });
    assert!(
        saved_on_blur
            .as_deref()
            .is_some_and(|note| note.starts_with("draft")),
        "losing focus to search box must still save non-empty draft, got: {saved_on_blur:?}"
    );

    // 重新聚焦备注框并直接编辑提交：不会卡死在组合态。
    harness.state_mut().outcomes.clear();
    let note_input = harness.get_by_label(&note_label);
    note_input.click();
    note_input.type_text("2");
    harness.step();
    harness.key_press(Key::Enter);
    harness.step();
    let saved_after_refocus = commands(harness.state()).into_iter().find_map(|cmd| match cmd {
        HistoryCommand::SetNote { id, note } if id == "a" => Some(note),
        _ => None,
    });
    assert!(
        saved_after_refocus
            .as_deref()
            .is_some_and(|note| note.starts_with("draft") && note.contains('2')),
        "re-focusing note after blur must submit on Enter, got: {saved_after_refocus:?}"
    );
}

#[test]
fn detail_drawer_loads_full_resolution_async_and_releases_on_switch_and_close() {
    use crate::capture::buffer::Frame;

    let dir = std::env::temp_dir().join(format!("cropmark-ui-history-full-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let big = Frame {
        width: 640,
        height: 400,
        rgba: [40u8, 80, 120, 255].repeat(640 * 400),
        scale: 2.0,
    };
    let rec = crate::history::record_frame(&dir, &big, 20, 1, Some("region"), None).unwrap();

    // IoService::request_full 异步解码原图，保留原始全分辨率尺寸而非 320px 缩略图。
    let mut io = IoService::start().expect("history io thread");
    io.request_full(dir.clone(), rec.id.clone());
    let mut loaded_full = None;
    for _ in 0..200 {
        for resp in io.poll() {
            if let IoResponse::Full { id, frame } = resp {
                loaded_full = Some((id, frame));
            }
        }
        if loaded_full.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let (id, frame) = loaded_full.expect("full image response");
    assert_eq!(id, rec.id);
    let frame = frame.expect("full image decodes");
    assert_eq!((frame.width, frame.height), (640, 400));

    // 切走选中条目或 release_textures() 时立即释放单槽位高分辨率纹理。
    let ctx = egui::Context::default();
    let now = now();
    let mut view = HistoryView::from_payload(
        payload(vec![
            entry("a", now, Some("region"), false, ""),
            entry("b", now - 1_000, Some("window"), false, ""),
        ]),
        20,
    );
    let (req_tx, _req_rx) = std::sync::mpsc::channel();
    let (resp_tx, resp_rx) = std::sync::mpsc::channel();
    view.io = Some(IoService {
        requests: req_tx,
        responses: resp_rx,
        loading: false,
        requested_thumbs: std::collections::HashSet::new(),
        requested_full: Some("a".into()),
    });
    view.selected = Some("a".into());
    resp_tx
        .send(IoResponse::Full {
            id: "a".into(),
            frame: Ok(frame),
        })
        .unwrap();
    view.poll_io(&ctx);
    assert!(view.has_detail_full("a"));

    // 切到 b：a 的高分辨率纹理立即释放。
    view.selected = Some("b".into());
    view.reconcile_detail_full();
    assert!(!view.has_any_detail_full());

    // release_textures 也清空原图纹理。
    view.selected = Some("b".into());
    resp_tx
        .send(IoResponse::Full {
            id: "b".into(),
            frame: Ok(Frame {
                width: 4,
                height: 4,
                rgba: [1u8, 2, 3, 255].repeat(16),
                scale: 1.0,
            }),
        })
        .unwrap();
    view.poll_io(&ctx);
    assert!(view.has_detail_full("b"));
    view.release_textures();
    assert!(!view.has_any_detail_full());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn detail_drawer_more_menu_emits_direct_ocr_and_qr_commands() {
    let mut harness = harness(payload(vec![entry(
        "a",
        now(),
        Some("region"),
        false,
        "ocr qr card",
    )]));
    harness.state_mut().view.selected = Some("a".into());
    harness.run();

    // 低频动作不常驻在详情抽屉 8 按钮墙中，而是收纳进「更多操作」菜单。
    assert!(harness.query_by_label(&i18n::t("history.ocr")).is_none());
    assert!(harness.query_by_label(&i18n::t("history.qr")).is_none());

    harness
        .get_by_label(&i18n::t("history.detail.more"))
        .click();
    harness.run();
    harness.get_by_label(&i18n::t("history.ocr")).click();
    harness.run();

    harness
        .get_by_label(&i18n::t("history.detail.more"))
        .click();
    harness.run();
    harness.get_by_label(&i18n::t("history.qr")).click();
    harness.run();

    let emitted = commands(harness.state());
    assert!(emitted.contains(&HistoryCommand::Ocr { id: "a".into() }));
    assert!(emitted.contains(&HistoryCommand::Qr { id: "a".into() }));
}

#[test]
fn multi_select_batch_favorite_delete_and_filter_pruning() {
    let now = now();
    let mut harness = harness(payload(vec![
        entry("a", now, Some("region"), false, "first"),
        entry("b", now - 1_000, Some("region"), false, "second"),
        entry("c", now - 2_000, Some("window"), false, "third"),
    ]));
    harness.run();

    // Shift 区间多选模拟（从 a 到 c）。
    harness.state_mut().view.selected_ids.insert("a".into());
    harness.state_mut().view.selected_ids.insert("b".into());
    harness.state_mut().view.selected_ids.insert("c".into());
    harness.run();

    // 切换筛选条件隐藏 "c"（window），不可见选中项应自动清理避免误删。
    harness.state_mut().view.mode_filter = ModeFilter::Region;
    harness.run();
    assert_eq!(harness.state().view.selected_ids.len(), 2);
    assert!(!harness.state().view.selected_ids.contains("c"));

    // 批量收藏按钮发出 SetFavoriteBatch。
    harness
        .get_by_label(&i18n::t("history.batch.favorite"))
        .click();
    harness.run();
    assert!(commands(harness.state()).contains(&HistoryCommand::SetFavoriteBatch {
        ids: vec!["a".into(), "b".into()],
        favorite: true,
    }));

    // 批量删除按钮打开确认条（初始焦点在取消），确认后发出 DeleteBatch。
    harness
        .get_by_label(&i18n::t("history.batch.delete"))
        .click();
    harness.run();
    assert!(harness
        .get_by_label(&i18n::t("history.cancel"))
        .is_focused());
    harness
        .get_by_label(&i18n::t("history.confirm_delete_accept"))
        .click();
    harness.run();
    assert!(commands(harness.state()).contains(&HistoryCommand::DeleteBatch {
        ids: vec!["a".into(), "b".into()],
    }));
    assert!(harness.state().view.selected_ids.is_empty());
}

#[test]
fn extended_search_matches_mode_dimensions_and_date() {
    let now = now();
    let mut e1 = entry("a", now, Some("window"), false, "meeting");
    e1.width = 1920;
    e1.height = 1080;
    let mut e2 = entry("b", now - 2 * DAY_MS, Some("long"), false, "doc");
    e2.width = 800;
    e2.height = 3600;
    let mut view = HistoryView::from_payload(payload(vec![e1, e2]), 20);

    // 按模式名搜索（英文 token 与本地化标签均可命中）。
    view.note_query = "window".into();
    assert_eq!(
        view.visible_entries(now)
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["a"]
    );
    view.note_query = i18n::t("history.mode.long");
    assert_eq!(
        view.visible_entries(now)
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["b"]
    );

    view.note_query = "  MEETING   window  1920×1080  ".into();
    assert_eq!(view.visible_entries(now).len(), 1);
    view.note_query = "meeting long".into();
    assert!(view.visible_entries(now).is_empty());

    // 按分辨率 WxH 搜索。
    view.note_query = "1920x1080".into();
    assert_eq!(
        view.visible_entries(now)
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["a"]
    );
    view.note_query = "800×3600".into();
    assert_eq!(
        view.visible_entries(now)
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["b"]
    );

    // 按日期关键词搜索。
    let civil = super::time::local_from_millis(now);
    view.note_query = format!("{:04}-{:02}-{:02}", civil.year, civil.month, civil.day);
    assert_eq!(
        view.visible_entries(now)
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["a"]
    );
}

#[test]
fn ocr_full_text_search_matches_entries_and_extracts_snippet() {
    let now = now();
    let mut e1 = entry("a", now, Some("region"), false, "");
    e1.ocr_text = Some("Quarterly invoice total USD 4820 for Cropmark Studio".into());
    e1.ocr_indexed = true;
    let mut e2 = entry("b", now - 1_000, Some("region"), false, "");
    e2.ocr_text = Some("本地离线文字索引检索测试".into());
    e2.ocr_indexed = true;
    let mut view = HistoryView::from_payload(payload(vec![e1, e2]), 20);

    view.note_query = "invoice".into();
    assert_eq!(
        view.visible_entries(now)
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["a"]
    );
    let snippet = super::ocr_match_snippet(
        "Quarterly invoice total USD 4820 for Cropmark Studio",
        "invoice",
    )
    .expect("snippet");
    assert!(snippet.to_lowercase().contains("invoice"));

    view.note_query = "离线文字".into();
    assert_eq!(
        view.visible_entries(now)
            .iter()
            .map(|e| e.id.as_str())
            .collect::<Vec<_>>(),
        vec!["b"]
    );
}

#[test]
fn detail_governance_and_batch_export_pin_emit_commands() {
    let now = now();
    let mut a = entry("a", now, Some("region"), true, "alpha");
    a.file_size = Some(128_000);
    let b = entry("b", now - 1_000, Some("window"), false, "beta");
    let mut harness = harness(payload(vec![a, b]));
    harness.state_mut().view.selected = Some("a".into());
    harness.state_mut().view.selected_ids.insert("a".into());
    harness.state_mut().view.selected_ids.insert("b".into());
    harness.state_mut().view.disk_stats.orphan_files = 2;
    harness.run();

    harness
        .get_by_label(&i18n::t("history.detail.more"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("history.detail.open_file"))
        .click();
    harness.run();

    harness
        .get_by_label(&i18n::t("history.detail.more"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("history.detail.reveal_file"))
        .click();
    harness.run();

    harness
        .get_by_label(&i18n::t("history.batch.export"))
        .click();
    harness
        .get_by_label(&i18n::t("history.batch.pin"))
        .click();
    harness.run();

    harness.get_by_label(&i18n::t("history.more")).click();
    harness.run();
    harness
        .get_by_label(&i18n::tp("history.cleanup_orphans_short", &[("count", "2")]))
        .click();
    harness.run();

    let emitted = commands(harness.state());
    assert!(emitted.contains(&HistoryCommand::OpenFile { id: "a".into() }));
    assert!(emitted.contains(&HistoryCommand::RevealFile { id: "a".into() }));
    assert!(emitted.contains(&HistoryCommand::ExportBatch {
        ids: vec!["a".into(), "b".into()],
    }));
    assert!(emitted.contains(&HistoryCommand::PinBatch {
        ids: vec!["a".into(), "b".into()],
    }));
    assert!(emitted.contains(&HistoryCommand::CleanupOrphans));
}

#[test]
fn toolbar_more_menu_emits_rebuild_clear_ocr_and_clear_history_commands() {
    let now = now();
    let a = entry("a", now, Some("region"), false, "alpha");
    let mut harness = harness(payload(vec![a]));
    harness.run();
    harness.check_accessibility();

    harness.get_by_label(&i18n::t("history.more")).click();
    harness.run();
    harness
        .get_by_label(&i18n::t("settings.history.rebuild_ocr"))
        .click();
    harness.run();

    harness.get_by_label(&i18n::t("history.more")).click();
    harness.run();
    harness
        .get_by_label(&i18n::t("settings.history.clear_ocr"))
        .click();
    harness.run();

    harness.get_by_label(&i18n::t("history.more")).click();
    harness.run();
    harness.get_by_label(&i18n::t("history.clear")).click();
    harness.run();
    assert!(harness
        .query_by_label(&i18n::t("history.confirm_clear"))
        .is_some());
    harness
        .get_by_label(&i18n::t("history.confirm_clear_accept"))
        .click();
    harness.run();

    let emitted = commands(harness.state());
    assert!(emitted.contains(&HistoryCommand::RebuildOcrIndex));
    assert!(emitted.contains(&HistoryCommand::ClearOcrIndex));
    assert!(emitted.contains(&HistoryCommand::Clear));
}

#[test]
fn empty_history_offers_capture_and_filtered_history_does_not() {
    let mut empty = harness(payload(Vec::new()));
    empty.run();
    let capture = i18n::t("guide.start_capture");
    empty.get_by_label(&capture).click();
    empty.run();
    assert!(empty.state().outcomes.contains(&HistoryOutcome::Capture));

    let mut filtered = harness(payload(vec![entry("a", now(), Some("region"), false, "")]));
    filtered.state_mut().view.note_query = "unmatched".into();
    filtered.run();
    assert!(filtered.query_by_label(&capture).is_none());
}

#[test]
fn list_mode_keeps_keyboard_selection_and_exposes_row_actions() {
    let now = now();
    let mut harness = harness(payload(vec![
        entry("a", now, Some("region"), false, "alpha"),
        entry("b", now - 1_000, Some("window"), false, "beta"),
    ]));
    harness.run();
    harness.get_by_label(&i18n::t("history.show_list")).click();
    harness.run();
    harness.check_accessibility();
    assert_eq!(harness.state().view.last_columns, 1);
    let first = harness.get_by_label_contains("alpha").rect();
    let second = harness.get_by_label_contains("beta").rect();
    assert!(first.bottom() <= second.top());
    harness
        .get_all_by_label(&i18n::t("history.copy"))
        .next()
        .unwrap()
        .click();
    harness.run();
    assert!(commands(harness.state()).contains(&HistoryCommand::Copy { id: "a".into() }));
    let row = egui_kittest::kittest::by()
        .role(egui::accesskit::Role::Button)
        .label_contains("alpha");
    harness.get(row).click();
    harness.run();
    harness.key_press(Key::ArrowDown);
    harness.run();
    assert_eq!(harness.state().view.selected.as_deref(), Some("b"));
    harness.get_by_label(&i18n::t("history.show_grid")).click();
    harness.run();
    assert!(!harness.state().view.list_view);
    assert_eq!(harness.state().view.selected.as_deref(), Some("b"));
}

#[test]
fn narrow_drawer_keeps_header_actions_clear_of_the_title() {
    let mut harness = harness(payload(vec![entry("a", now(), Some("window"), false, "")]));
    harness.state_mut().view.selected = Some("a".into());
    for width in [560.0, 720.0, 960.0] {
        harness.set_size(egui::vec2(width, 520.0));
        harness.run();
        let title = harness
            .get_by_label(&i18n::t("history.detail.title"))
            .rect();
        let fav = harness
            .get_all_by_label(&i18n::t("history.favorite"))
            .last()
            .expect("detail favorite")
            .rect();
        let more = harness
            .get_by_label(&i18n::t("history.detail.more"))
            .rect();
        assert!(title.right() < fav.left(), "{width}: {title:?} {fav:?}");
        assert!(fav.right() <= more.left(), "{width}: {fav:?} {more:?}");
    }
}

#[test]
fn toolbar_omits_disk_badge_and_shortcuts_strip_and_keeps_search_inline_with_orphans() {
    let mut harness = harness(payload(vec![entry("a", now(), Some("region"), false, "alpha")]));
    harness.state_mut().view.disk_stats.total_bytes = 2_048_000;
    harness.state_mut().view.disk_stats.orphan_files = 3;
    harness.run();
    harness.check_accessibility();

    // 顶栏不再显示容量角标，也不再渲染底部常驻快捷键提示条。
    assert!(harness
        .query_by_label(&crate::updates::format_bytes(2_048_000))
        .is_none());
    #[cfg(target_os = "macos")]
    let mod_label = "Cmd";
    #[cfg(not(target_os = "macos"))]
    let mod_label = "Ctrl";
    assert!(harness
        .query_by_label(&i18n::tp("history.shortcuts_hint", &[("mod", mod_label)]))
        .is_none());

    // 存在孤立缓存时清理项收纳进「更多」菜单，不再把搜索栏挤到第二行。
    let title_rect = harness.get_by_label(&i18n::t("history.title")).rect();
    let search_rect = harness
        .get_by_label(&i18n::t("history.filter.note_label"))
        .rect();
    assert!(
        (search_rect.center().y - title_rect.center().y).abs() < 16.0,
        "search box should remain on the toolbar row when orphan files exist: title={title_rect:?}, search={search_rect:?}"
    );
}

#[test]
fn detail_stage_supports_click_reedit_drag_out_and_more_menu_actions() {
    let mut item = entry("a", now(), Some("region"), true, "fav note");
    item.ocr_text = Some("Indexed invoice #42".into());
    item.ocr_indexed = true;
    let mut harness = harness(payload(vec![item]));
    harness.state_mut().view.selected = Some("a".into());
    harness.run();
    harness.check_accessibility();

    // 移除独立拖出横条与收藏保护角标。
    assert!(harness
        .query_by_label(&i18n::t("history.detail.drag_out"))
        .is_none());
    assert!(harness
        .query_by_label(&i18n::t("history.favorite_protected"))
        .is_none());

    // 详情抽屉「更多操作」菜单包含快存与复制为文件等低频动作。
    harness
        .get_by_label(&i18n::t("history.detail.more"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("history.detail.quick_save"))
        .click();
    harness.run();

    harness
        .get_by_label(&i18n::t("history.detail.more"))
        .click();
    harness.run();
    harness
        .get_by_label(&i18n::t("history.detail.copy_file"))
        .click();
    harness.run();

    // 大图舞台单击触发再编辑，按住拖动 >=6px 触发原生拖出 DragOut。
    let reedit_label = i18n::t("history.reedit");
    let stage = harness
        .get_all_by_label(&reedit_label)
        .next()
        .expect("detail stage button");
    let stage_center = stage.rect().center();
    stage.click();
    harness.run();

    harness.input_mut().events.push(egui::Event::PointerMoved(stage_center));
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: stage_center,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();
    let drag_target = stage_center + egui::vec2(24.0, 0.0);
    harness.input_mut().events.push(egui::Event::PointerMoved(drag_target));
    harness.step();
    harness.input_mut().events.push(egui::Event::PointerButton {
        pos: drag_target,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    harness.step();

    let emitted = commands(harness.state());
    assert!(emitted.contains(&HistoryCommand::QuickSave { id: "a".into() }));
    assert!(emitted.contains(&HistoryCommand::CopyFile { id: "a".into() }));
    assert!(emitted.contains(&HistoryCommand::Reedit { id: "a".into() }));
    assert!(emitted.contains(&HistoryCommand::DragOut { id: "a".into() }));
}

#[test]
fn card_hover_bar_is_trimmed_and_context_menu_exposes_all_single_entry_actions() {
    let mut harness = harness(payload(vec![entry(
        "a",
        now(),
        Some("region"),
        false,
        "menu target",
    )]));
    harness.run();

    // 悬停条精简为 4 项高频（复制/贴图/再编辑/收藏），不再直接放 OCR/二维码。
    let card = harness.get_by_label_contains("menu target");
    let card_center = card.rect().center();
    card.hover();
    harness.run();
    assert!(harness.query_by_label(&i18n::t("history.copy")).is_some());
    assert!(harness.query_by_label(&i18n::t("history.pin")).is_some());
    assert!(harness.query_by_label(&i18n::t("history.reedit")).is_some());
    assert!(harness
        .query_by_role_and_label(egui::accesskit::Role::Button, &i18n::t("history.favorite"))
        .is_some());
    assert!(harness.query_by_label(&i18n::t("history.ocr")).is_none());
    assert!(harness.query_by_label(&i18n::t("history.qr")).is_none());

    // 右键菜单补齐保存、复制为文件、OCR、二维码等全部单条操作。
    let open_context_menu = |h: &mut Harness<'static, TestState>| {
        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(card_center));
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: card_center,
            button: egui::PointerButton::Secondary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: card_center,
            button: egui::PointerButton::Secondary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.run();
    };

    for (key, expected) in [
        ("history.detail.save", HistoryCommand::Save { id: "a".into() }),
        (
            "history.detail.copy_file",
            HistoryCommand::CopyFile { id: "a".into() },
        ),
        ("history.ocr", HistoryCommand::Ocr { id: "a".into() }),
        ("history.qr", HistoryCommand::Qr { id: "a".into() }),
    ] {
        open_context_menu(&mut harness);
        harness.get_by_label(&i18n::t(key)).click();
        harness.run();
        assert!(
            commands(harness.state()).contains(&expected),
            "context menu action {key} should emit {expected:?}"
        );
    }
}

#[test]
fn keyboard_enter_on_focused_more_or_filter_menu_opens_menu_without_reedit() {
    let mut harness = harness(payload(vec![entry(
        "a",
        now(),
        Some("region"),
        false,
        "keyboard target",
    )]));
    harness.state_mut().view.selected = Some("a".into());
    harness.run();

    // 1) 聚焦详情抽屉「更多操作」按钮并按 Enter：只打开菜单，不触发 Reedit。
    harness
        .get_by_label(&i18n::t("history.detail.more"))
        .focus();
    harness.step();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(
        egui::Popup::is_any_open(&harness.ctx),
        "Enter on focused history.detail.more should open popup menu"
    );
    assert!(harness.query_by_label(&i18n::t("history.ocr")).is_some());
    assert!(
        !commands(harness.state()).contains(&HistoryCommand::Reedit { id: "a".into() }),
        "Enter on focused history.detail.more must not trigger Reedit"
    );
    harness.key_press(Key::Escape);
    harness.run();
    assert!(!egui::Popup::is_any_open(&harness.ctx));

    // 2) 聚焦顶栏「更多管理」按钮并按 Enter：只打开菜单，不触发 Reedit。
    harness.get_by_label(&i18n::t("history.more")).focus();
    harness.step();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(
        egui::Popup::is_any_open(&harness.ctx),
        "Enter on focused history.more should open popup menu"
    );
    assert!(harness
        .query_by_label(&i18n::t("settings.history.rebuild_ocr"))
        .is_some());
    assert!(
        !commands(harness.state()).contains(&HistoryCommand::Reedit { id: "a".into() }),
        "Enter on focused history.more must not trigger Reedit"
    );
    harness.key_press(Key::Escape);
    harness.run();

    // 3) 聚焦筛选下拉框并按 Enter：只打开下拉，不触发 Reedit。
    harness
        .get_by_label(&i18n::t("history.filter.time_label"))
        .focus();
    harness.step();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(
        egui::Popup::is_any_open(&harness.ctx),
        "Enter on focused time ComboBox should open dropdown"
    );
    assert!(
        !commands(harness.state()).contains(&HistoryCommand::Reedit { id: "a".into() }),
        "Enter on focused time ComboBox must not trigger Reedit"
    );
    harness.key_press(Key::Escape);
    harness.run();

    // 4) 清除其他控件键盘焦点后按 Enter：正常触发选中条目的 Reedit。
    harness.ctx.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.surrender_focus(id);
        }
    });
    harness.step();
    harness.key_press(Key::Enter);
    harness.run();
    assert!(commands(harness.state()).contains(&HistoryCommand::Reedit { id: "a".into() }));
}

fn collect_rect_shapes(
    shapes: &[egui::epaint::ClippedShape],
    out: &mut Vec<egui::epaint::RectShape>,
) {
    for clipped in shapes {
        match &clipped.shape {
            egui::Shape::Rect(rect) => out.push(rect.clone()),
            egui::Shape::Vec(nested) => {
                for shape in nested {
                    if let egui::Shape::Rect(rect) = shape {
                        out.push(rect.clone());
                    }
                }
            }
            _ => {}
        }
    }
}

#[test]
fn confirm_and_batch_buttons_preserve_focus_stroke_without_resting_border() {
    for dark in [false, true] {
        let palette = crate::ui::theme::Palette::new(crate::ui::theme::Accent::Cobalt, dark);
        let mut theme_applied = false;
        let mut harness = Harness::builder()
            .with_size(egui::vec2(960.0, 640.0))
            .with_context_setup(|ctx| {
                ctx.set_fonts(test_fonts());
            })
            .build_ui_state(
                move |ui, state: &mut TestState| {
                    if !theme_applied {
                        crate::ui::theme::Theme::with(
                            if dark {
                                crate::ui::theme::ThemeMode::Dark
                            } else {
                                crate::ui::theme::ThemeMode::Light
                            },
                            crate::ui::theme::Accent::Cobalt,
                        )
                        .apply(ui.ctx(), dark);
                        theme_applied = true;
                    }
                    let outcome = history_ui(ui, &mut state.view);
                    if !outcome.is_empty() {
                        state.outcomes.push(outcome);
                    }
                },
                TestState {
                    view: HistoryView::from_payload(
                        payload(vec![entry("a", now(), Some("region"), false, "alpha")]),
                        20,
                    ),
                    outcomes: Vec::new(),
                },
            );
        harness.state_mut().view.selected = Some("a".into());
        harness.state_mut().view.selected_ids.insert("a".into());
        harness.run();

        // 批量删除按钮：静止态无边框，聚焦态绘制 accent 焦点描边。
        let batch_del_label = i18n::t("history.batch.delete");
        let batch_del_rect = harness.get_by_label(&batch_del_label).rect();
        let mut resting_rects = Vec::new();
        collect_rect_shapes(&harness.output().shapes, &mut resting_rects);
        assert!(
            !resting_rects.iter().any(|shape| {
                shape.rect.intersects(batch_del_rect)
                    && (shape.rect.width() - batch_del_rect.width()).abs() <= 2.0
                    && (shape.rect.height() - batch_del_rect.height()).abs() <= 2.0
                    && shape.stroke.width > 0.0
            }),
            "resting batch delete button (dark={dark}) must stay borderless"
        );

        harness.get_by_label(&batch_del_label).focus();
        harness.run();
        harness.step();
        let mut focused_rects = Vec::new();
        collect_rect_shapes(&harness.output().shapes, &mut focused_rects);
        assert!(
            focused_rects.iter().any(|shape| {
                shape.rect.intersects(batch_del_rect)
                    && (shape.rect.width() - batch_del_rect.width()).abs() <= 4.0
                    && (shape.rect.height() - batch_del_rect.height()).abs() <= 4.0
                    && shape.stroke == egui::Stroke::new(1.0, palette.accent)
            }),
            "focused batch delete button (dark={dark}) must draw accent focus stroke"
        );

        // 点击批量删除弹出确认条：自动聚焦的取消按钮必须具备可见焦点描边，确认删除按钮聚焦同样可见。
        harness.get_by_label(&batch_del_label).click();
        harness.run();
        harness.step();
        let cancel_label = i18n::t("history.cancel");
        let accept_label = i18n::t("history.confirm_delete_accept");
        assert!(harness.get_by_label(&cancel_label).is_focused());
        let cancel_rect = harness.get_by_label(&cancel_label).rect();
        let accept_rect = harness.get_by_label(&accept_label).rect();

        let mut confirm_rects = Vec::new();
        collect_rect_shapes(&harness.output().shapes, &mut confirm_rects);
        assert!(
            confirm_rects.iter().any(|shape| {
                shape.rect.intersects(cancel_rect)
                    && (shape.rect.width() - cancel_rect.width()).abs() <= 4.0
                    && (shape.rect.height() - cancel_rect.height()).abs() <= 4.0
                    && shape.stroke == egui::Stroke::new(1.0, palette.accent)
            }),
            "auto-focused cancel button (dark={dark}) must draw accent focus stroke"
        );
        assert!(
            !confirm_rects.iter().any(|shape| {
                shape.rect.intersects(accept_rect)
                    && (shape.rect.width() - accept_rect.width()).abs() <= 2.0
                    && (shape.rect.height() - accept_rect.height()).abs() <= 2.0
                    && shape.stroke.width > 0.0
            }),
            "unfocused accept delete button (dark={dark}) must stay borderless"
        );

        harness.get_by_label(&accept_label).focus();
        harness.run();
        harness.step();
        let mut accept_focus_rects = Vec::new();
        collect_rect_shapes(&harness.output().shapes, &mut accept_focus_rects);
        assert!(
            accept_focus_rects.iter().any(|shape| {
                shape.rect.intersects(accept_rect)
                    && (shape.rect.width() - accept_rect.width()).abs() <= 4.0
                    && (shape.rect.height() - accept_rect.height()).abs() <= 4.0
                    && shape.stroke == egui::Stroke::new(1.0, palette.accent)
            }),
            "focused accept delete button (dark={dark}) must draw accent focus stroke"
        );
    }
}
