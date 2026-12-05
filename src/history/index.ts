import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { NOTICE_AUTO_HIDE_MS } from "../feedback";
import { commandKeyLabel, isApplePlatform, localeTag, t, type CatalogKey } from "../i18n";
import { icons } from "../icons";
import "./history.css";

interface HistoryEntryView {
  id: string;
  createdAt: number;
  width: number;
  height: number;
  thumbMissing: boolean;
  imageMissing: boolean;
  mode: string | null;
  favorite: boolean;
  note: string;
}

/** R6:当前可撤销的删除/清空批;`expiresAt` 为 Unix 毫秒,与后端 8 秒窗口同源。 */
interface PendingUndo {
  kind: "delete" | "clear";
  count: number;
  expiresAt: number;
}

interface HistoryListPayload {
  entries: HistoryEntryView[];
  notice: string | null;
  toolsEnabled: boolean;
  pendingUndo: PendingUndo | null;
}

type TimeRange = "all" | "today" | "7d" | "30d";
type ModeFilter = "all" | "region" | "window" | "fullscreen" | "long";

const DAY_MS = 24 * 60 * 60 * 1000;

// 时间格式化器按 locale + 选项缓存为模块级单例:整表重绘每行都要格式化
// 时间,不缓存则每次 render 每行新建 2-3 个 Intl.DateTimeFormat;语言切换
// 时缓存 key 不同,自动重建。
const timeFormatters = new Map<string, Intl.DateTimeFormat>();

function cachedFormatter(tag: string, options: Intl.DateTimeFormatOptions): Intl.DateTimeFormat {
  const key = `${tag}:${JSON.stringify(options)}`;
  let formatter = timeFormatters.get(key);
  if (!formatter) {
    formatter = new Intl.DateTimeFormat(tag, options);
    timeFormatters.set(key, formatter);
  }
  return formatter;
}

function startOfLocalDay(ms: number): number {
  const date = new Date(ms);
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

/** 行内动作按钮的焦点锚点:条目 id + 动作名,用于整表重建后重新定位焦点。 */
type EntryActionFocus = { id: string; action: string };

function entryActionFocus(element: Element | null): EntryActionFocus | null {
  if (!(element instanceof HTMLButtonElement)) {
    return null;
  }
  const action = element.dataset.entryAction;
  const row = element.closest("[data-entry-id]");
  if (!action || !(row instanceof HTMLElement)) {
    return null;
  }
  const id = row.dataset.entryId;
  return id ? { id, action } : null;
}

/** 今天按本地日历日;最近 7/30 天按滚动窗口,含当前时刻。 */
function matchesTime(createdAt: number, range: TimeRange, now: number): boolean {
  if (range === "all") {
    return true;
  }
  if (!Number.isFinite(createdAt)) {
    return false;
  }
  if (range === "today") {
    return startOfLocalDay(createdAt) === startOfLocalDay(now);
  }
  const days = range === "7d" ? 7 : 30;
  return createdAt >= now - days * DAY_MS;
}

/** 无模式的旧记录只在「全部模式」下出现。 */
function matchesMode(mode: string | null, filter: ModeFilter): boolean {
  return filter === "all" || mode === filter;
}

/** 关键词只匹配备注,大小写不敏感;空白关键词不筛选。 */
function matchesNote(note: string, query: string): boolean {
  const needle = query.trim().toLocaleLowerCase();
  return needle.length === 0 || note.toLocaleLowerCase().includes(needle);
}

function visibleEntries(
  entries: HistoryEntryView[],
  toolsEnabled: boolean,
  timeRange: TimeRange,
  modeFilter: ModeFilter,
  noteQuery: string,
  favoritesOnly: boolean,
  now = Date.now(),
): HistoryEntryView[] {
  if (!toolsEnabled) {
    return entries.slice();
  }
  const matched = entries.filter(
    (entry) =>
      matchesTime(entry.createdAt, timeRange, now) &&
      matchesMode(entry.mode, modeFilter) &&
      matchesNote(entry.note, noteQuery) &&
      (!favoritesOnly || entry.favorite),
  );
  matched.sort((left, right) => {
    if (left.favorite !== right.favorite) {
      return left.favorite ? -1 : 1;
    }
    return right.createdAt - left.createdAt;
  });
  return matched;
}

function modeLabelKey(mode: string): CatalogKey | null {
  switch (mode) {
    case "region":
      return "history.mode.region";
    case "window":
      return "history.mode.window";
    case "fullscreen":
      return "history.mode.fullscreen";
    case "long":
      return "history.mode.long";
    default:
      return null;
  }
}

const TIME_FILTERS: Array<{ value: Exclude<TimeRange, "all">; labelKey: CatalogKey }> = [
  { value: "today", labelKey: "history.filter.time_today" },
  { value: "7d", labelKey: "history.filter.time_7d" },
  { value: "30d", labelKey: "history.filter.time_30d" },
];

const MODE_FILTERS: Array<{
  value: Exclude<ModeFilter, "all">;
  labelKey: CatalogKey;
  icon: string;
}> = [
  { value: "region", labelKey: "history.filter.mode_region", icon: icons.region },
  { value: "window", labelKey: "history.filter.mode_window", icon: icons.window },
  { value: "fullscreen", labelKey: "history.filter.mode_fullscreen", icon: icons.fullscreen },
  { value: "long", labelKey: "history.filter.mode_long", icon: icons.long },
];

/** 按本地日历把列表分段;收藏置顶时单独成段。 */
function groupKey(entry: HistoryEntryView, toolsEnabled: boolean, now: number): CatalogKey {
  if (toolsEnabled && entry.favorite) {
    return "history.group.favorites";
  }
  const age = startOfLocalDay(now) - startOfLocalDay(entry.createdAt);
  if (!Number.isFinite(age) || age > 30 * DAY_MS) {
    return "history.group.earlier";
  }
  if (age <= 0) {
    return "history.group.today";
  }
  if (age <= DAY_MS) {
    return "history.group.yesterday";
  }
  return age < 7 * DAY_MS ? "history.group.week" : "history.group.month";
}

// 历史视图:按时间展示本机保存的截图缩略图,每条可再编辑、复制、贴图或
// 删除,也可清空全部。开启「历史检索与收藏」后可按时间/模式筛选、收藏置顶
// 并检索备注;关闭开关只恢复原来的时间列表,索引中的模式、收藏和备注仍保留。
export function mountHistory(root: HTMLElement): () => void {
  root.className = "history-root";
  root.innerHTML = `
    <div class="shell">
      <aside class="history-sidebar">
        <div class="history-sidebar-head" data-tauri-drag-region>
          <span class="mark" aria-hidden="true" data-tauri-drag-region></span>
          <span class="name" data-tauri-drag-region data-i18n="history.title">历史记录</span>
        </div>
        <nav class="history-filters" data-filters data-i18n-aria-label="history.filter.group" aria-label="筛选历史" hidden>
          <div class="history-filter-group">
            <button type="button" class="history-filter" data-filter-all aria-pressed="true">${icons.grid}<span data-i18n="history.filter.all">全部截图</span><span class="history-filter-count" data-filter-count="all"></span></button>
            <button type="button" class="history-filter" data-filter-favorites aria-pressed="false">${icons.star}<span data-i18n="history.filter.favorites">收藏</span><span class="history-filter-count" data-filter-count="favorites"></span></button>
          </div>
          <div class="history-filter-group" role="group" data-i18n-aria-label="history.filter.time_label" aria-label="时间范围">
            <h2 data-i18n="history.filter.time_label">时间范围</h2>
            ${TIME_FILTERS.map(
              ({ value, labelKey }) =>
                `<button type="button" class="history-filter" data-filter-time="${value}" aria-pressed="false">${icons.calendar}<span data-i18n="${labelKey}">${t(labelKey)}</span><span class="history-filter-count" data-filter-count="time-${value}"></span></button>`,
            ).join("")}
          </div>
          <div class="history-filter-group" role="group" data-i18n-aria-label="history.filter.mode_label" aria-label="采集模式">
            <h2 data-i18n="history.filter.mode_label">采集模式</h2>
            ${MODE_FILTERS.map(
              ({ value, labelKey, icon }) =>
                `<button type="button" class="history-filter" data-filter-mode="${value}" aria-pressed="false">${icon}<span data-i18n="${labelKey}">${t(labelKey)}</span><span class="history-filter-count" data-filter-count="mode-${value}"></span></button>`,
            ).join("")}
          </div>
        </nav>
        <button type="button" class="history-clear" data-action="clear">${icons.trash}<span data-i18n="history.clear">清空全部</span></button>
      </aside>
      <main class="history-main">
        <header class="history-topbar" data-tauri-drag-region>
          <label class="history-search-wrap" data-search-wrap>
            ${icons.search}
            <input class="history-search" data-filter="note" type="search" autocomplete="off" data-i18n-aria-label="history.filter.note_label" data-i18n-placeholder="history.filter.note_placeholder" aria-label="搜索备注" placeholder="搜索备注" />
            <kbd class="search-kbd" aria-hidden="true">${isApplePlatform() ? `${commandKeyLabel()}F` : `${commandKeyLabel()}+F`}</kbd>
          </label>
          <button type="button" class="history-filter-clear" data-action="clear-filters" data-i18n="history.filter.clear" hidden>清除筛选</button>
          <span class="history-count" data-count data-tauri-drag-region hidden></span>
          <span class="history-topbar-spacer" data-tauri-drag-region></span>
          <button type="button" class="icon-btn" data-action="close" data-i18n-aria-label="history.close" aria-label="关闭">${icons.close}</button>
        </header>
        <div class="history-body">
          <p class="notice" data-notice role="alert" hidden></p>
          <div class="history-list" data-list></div>
          <p class="history-loading" data-loading role="status"><span class="progress" aria-hidden="true"></span><span data-i18n="history.loading">正在加载历史记录…</span></p>
          <div class="history-empty" data-empty hidden>
            <span class="history-empty-mark crop-marks" aria-hidden="true">${icons.capture}</span>
            <p data-empty-text data-i18n="history.empty">暂无历史记录。截图完成后会自动出现在这里。</p>
            <button type="button" class="history-filter-clear" data-empty-clear data-i18n="history.filter.clear" hidden>清除筛选</button>
          </div>
          <div class="history-floats">
            <p class="history-status" data-status role="status" hidden></p>
            <p class="history-undo" data-undo role="status" hidden>
              <span class="history-undo-text" data-undo-text></span>
              <button type="button" class="history-undo-btn" data-undo-action data-i18n="history.undo.action">撤销</button>
              <span class="history-undo-bar" data-undo-bar aria-hidden="true"></span>
            </p>
            <div class="history-confirm" data-confirm role="alertdialog" data-i18n-aria-label="history.confirm_group" aria-label="确认操作" hidden>
              <p class="history-confirm-text" data-confirm-text></p>
              <div class="history-confirm-actions">
                <button type="button" class="history-btn history-btn-quiet" data-confirm-cancel data-i18n="history.cancel">取消</button>
                <button type="button" class="history-btn history-btn-danger history-confirm-accept" data-confirm-accept data-i18n="history.accept">确认</button>
              </div>
            </div>
          </div>
        </div>
      </main>
    </div>
  `;

  const filtersEl = root.querySelector("[data-filters]");
  const searchWrapEl = root.querySelector("[data-search-wrap]");
  const searchEl = root.querySelector("[data-filter=note]");
  const clearFiltersEl = root.querySelector("[data-action=clear-filters]");
  const noticeEl = root.querySelector("[data-notice]");
  const statusEl = root.querySelector("[data-status]");
  const undoEl = root.querySelector("[data-undo]");
  const undoTextEl = root.querySelector("[data-undo-text]");
  const undoBtn = root.querySelector("[data-undo-action]");
  const confirmEl = root.querySelector("[data-confirm]");
  const confirmTextEl = root.querySelector("[data-confirm-text]");
  const confirmAcceptEl = root.querySelector("[data-confirm-accept]");
  const confirmCancelEl = root.querySelector("[data-confirm-cancel]");
  const listEl = root.querySelector("[data-list]");
  const countEl = root.querySelector("[data-count]");
  const emptyEl = root.querySelector("[data-empty]");
  const emptyTextEl = root.querySelector("[data-empty-text]");
  const emptyClearEl = root.querySelector("[data-empty-clear]");
  const loadingEl = root.querySelector("[data-loading]");
  const clearEl = root.querySelector("[data-action=clear]");
  const closeEl = root.querySelector("[data-action=close]");
  if (
    !(filtersEl instanceof HTMLElement) ||
    !(searchWrapEl instanceof HTMLElement) ||
    !(searchEl instanceof HTMLInputElement) ||
    !(clearFiltersEl instanceof HTMLButtonElement) ||
    !(noticeEl instanceof HTMLElement) ||
    !(statusEl instanceof HTMLElement) ||
    !(undoEl instanceof HTMLElement) ||
    !(undoTextEl instanceof HTMLElement) ||
    !(undoBtn instanceof HTMLButtonElement) ||
    !(confirmEl instanceof HTMLElement) ||
    !(confirmTextEl instanceof HTMLElement) ||
    !(confirmAcceptEl instanceof HTMLButtonElement) ||
    !(confirmCancelEl instanceof HTMLButtonElement) ||
    !(listEl instanceof HTMLElement) ||
    !(countEl instanceof HTMLElement) ||
    !(emptyEl instanceof HTMLElement) ||
    !(emptyTextEl instanceof HTMLElement) ||
    !(emptyClearEl instanceof HTMLButtonElement) ||
    !(loadingEl instanceof HTMLElement) ||
    !(clearEl instanceof HTMLButtonElement) ||
    !(closeEl instanceof HTMLButtonElement)
  ) {
    return () => undefined;
  }

  let busy = false;
  let applyingDom = false;
  let lastPayload: HistoryListPayload | null = null;
  let timeRange: TimeRange = "all";
  let modeFilter: ModeFilter = "all";
  let noteQuery = "";
  let favoritesOnly = false;
  const noteDrafts = new Map<string, string>();
  let statusState: { key: CatalogKey | null; text: string; isError: boolean } = {
    key: null,
    text: "",
    isError: false,
  };
  // macOS 的 WKWebView 不提供 window.confirm(wry 未实现该面板,恒按取消处理),
  // 确认一律走窗口内确认条,三平台行为一致,也不新增插件与权限依赖。
  type PendingConfirm = { kind: "delete"; id: string } | { kind: "clear" };
  let pendingConfirm: PendingConfirm | null = null;
  // 打开确认条的触发按钮:确认条关闭后焦点还原到它(键盘用户不丢上下文)。
  let confirmTrigger: HTMLElement | null = null;
  // R6:撤销条跟随后端 pending-delete 生命周期;隐藏计时按 `expiresAt` 剩余
  // 时长对齐 8 秒窗口,不复用 3600ms 的结果反馈常量(此处窗口即撤销机会本身)。
  let undoTimer: number | undefined;

  const hideUndo = (): void => {
    if (undoTimer !== undefined) {
      window.clearTimeout(undoTimer);
      undoTimer = undefined;
    }
    undoEl.hidden = true;
  };

  const showUndo = (pending: PendingUndo): void => {
    if (undoTimer !== undefined) {
      window.clearTimeout(undoTimer);
    }
    const remaining = pending.expiresAt - Date.now();
    if (remaining <= 0) {
      // 窗口已过期(筛选/语言切换等本地重绘携带的陈旧 pendingUndo):
      // 直接保持隐藏,不先显示再 0ms 隐藏造成单帧闪现。
      undoEl.hidden = true;
      undoTimer = undefined;
      return;
    }
    undoTextEl.textContent = t(
      pending.kind === "clear" ? "history.undo.cleared" : "history.undo.deleted",
      { count: pending.count },
    );
    undoEl.hidden = false;
    const undoBar = undoEl.querySelector<HTMLElement>("[data-undo-bar]");
    if (undoBar) {
      undoBar.style.animation = "none";
      void undoBar.offsetWidth;
      undoBar.style.animation = `history-undo-drain ${Math.max(100, Math.round(remaining))}ms linear forwards`;
    }
    undoTimer = window.setTimeout(hideUndo, remaining);
  };

  const confirmMessage = (pending: PendingConfirm): string =>
    pending.kind === "delete" ? t("history.confirm_delete") : t("history.confirm_clear");
  const confirmAcceptLabel = (pending: PendingConfirm): string =>
    pending.kind === "delete" ? t("history.confirm_delete_accept") : t("history.confirm_clear_accept");

  const filtersActive = (): boolean =>
    timeRange !== "all" || modeFilter !== "all" || favoritesOnly || noteQuery.trim().length > 0;

  // busy 期间操作按钮给禁用可视态;因图像缺失而常驻禁用的按钮保持禁用;
  // 空列表时清空按钮同样禁用,不再弹「清空全部历史记录?」空确认。
  // 按钮被禁用的瞬间浏览器会把落在其上的焦点移走,render 读 activeElement
  // 已拿不到:禁用前记下「条目 id + 动作名」,render 重建后据此还原焦点。
  let disabledFocus: EntryActionFocus | null = null;

  const syncBusy = (): void => {
    disabledFocus = busy ? entryActionFocus(document.activeElement) : null;
    clearEl.disabled = busy || (lastPayload?.entries.length ?? 0) === 0;
    confirmAcceptEl.disabled = busy;
    undoBtn.disabled = busy;
    listEl
      .querySelectorAll<HTMLButtonElement>("[data-entry-action]")
      .forEach((button) => {
        button.disabled = busy;
      });
  };

  const setBusy = (value: boolean): void => {
    busy = value;
    syncBusy();
  };

  const setConfirmBlocked = (blocked: boolean): void => {
    filtersEl.inert = blocked;
    listEl.inert = blocked;
    emptyEl.inert = blocked;
    undoEl.inert = blocked;
    clearEl.inert = blocked;
  };

  const hideConfirm = (): void => {
    pendingConfirm = null;
    confirmEl.hidden = true;
    setConfirmBlocked(false);
    confirmTextEl.textContent = "";
    confirmAcceptEl.textContent = t("history.accept");
    const trigger = confirmTrigger;
    confirmTrigger = null;
    // 仅当焦点还在确认条内时才还原,不打断用户已移走的焦点。
    if (trigger && trigger.isConnected && confirmEl.contains(document.activeElement)) {
      trigger.focus();
    }
  };

  const showConfirm = (pending: PendingConfirm, trigger?: HTMLElement): void => {
    pendingConfirm = pending;
    confirmTrigger =
      trigger ??
      (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    confirmTextEl.textContent = confirmMessage(pending);
    confirmAcceptEl.textContent = confirmAcceptLabel(pending);
    setConfirmBlocked(true);
    confirmEl.hidden = false;
    // 初始焦点落在取消,键盘 Enter 不会直接触发破坏性操作。
    confirmCancelEl.focus();
  };

  const renderStatus = (): void => {
    const message = statusState.key ? t(statusState.key) : statusState.text;
    statusEl.hidden = message.length === 0;
    statusEl.textContent = message;
    statusEl.classList.toggle("is-error", statusState.isError);
  };

  // 结果态(已复制/已收藏)按共享时长自动隐藏(ADR-2);错误常驻直到下一次操作覆盖。
  let statusTimer = 0;
  const scheduleStatusHide = (): void => {
    if (statusTimer) {
      window.clearTimeout(statusTimer);
      statusTimer = 0;
    }
    statusTimer = window.setTimeout(() => {
      statusTimer = 0;
      statusState = { key: null, text: "", isError: false };
      renderStatus();
    }, NOTICE_AUTO_HIDE_MS);
  };

  const setStatusKey = (key: CatalogKey, isError = false): void => {
    statusState = { key, text: "", isError };
    renderStatus();
    if (isError) {
      if (statusTimer) {
        window.clearTimeout(statusTimer);
        statusTimer = 0;
      }
    } else {
      scheduleStatusHide();
    }
  };

  const setStatusText = (text: string, isError = false): void => {
    statusState = { key: null, text, isError };
    renderStatus();
    if (!isError) {
      scheduleStatusHide();
    }
  };

  const errorMessage = (error: unknown): string =>
    error instanceof Error ? error.message : String(error);

  const formatTime = (createdAt: number): { label: string; title: string } => {
    const date = new Date(createdAt);
    if (Number.isNaN(date.getTime())) {
      const unknown = t("history.unknown_time");
      return { label: unknown, title: unknown };
    }
    const tag = localeTag();
    const title = cachedFormatter(tag, {}).format(date);
    const clock = cachedFormatter(tag, {
      hour: "2-digit",
      minute: "2-digit",
    }).format(date);
    const dayStart = (value: Date): number =>
      new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime();
    const day = dayStart(date);
    const now = new Date();
    if (day === dayStart(now)) {
      return { label: t("history.today", { time: clock }), title };
    }
    const yesterday = new Date(now);
    yesterday.setDate(now.getDate() - 1);
    if (day === dayStart(yesterday)) {
      return { label: t("history.yesterday", { time: clock }), title };
    }
    const sameYear = date.getFullYear() === now.getFullYear();
    const label = cachedFormatter(tag, {
      year: sameYear ? undefined : "numeric",
      month: "numeric",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    }).format(date);
    return { label, title };
  };

  // 缩略图按记录 id 缓存 blob URL:筛选输入、备注保存、聚焦刷新都会整表
  // 重绘,不缓存则每次都重取一遍并闪空。容量上限内先进先出回收。上限 200
  // 与设置允许的最大历史保留条数(5-200)对齐:调高保留条数的用户聚焦/筛选
  // 时不再有上百条缩略图反复走 get_history_thumbnail IPC + 解码 + 整批闪白;
  // 200 张缩略图 blob URL 的内存量级在几 MB 内,超出部分仍按先进先出回收。
  const thumbUrls = new Map<string, string>();
  const thumbFailures = new Set<string>();
  const THUMB_CACHE_LIMIT = 200;

  const rememberThumb = (id: string, url: string): void => {
    if (thumbUrls.size >= THUMB_CACHE_LIMIT && !thumbUrls.has(id)) {
      const oldest = thumbUrls.keys().next().value;
      if (oldest !== undefined) {
        URL.revokeObjectURL(thumbUrls.get(oldest)!);
        thumbUrls.delete(oldest);
      }
    }
    thumbUrls.set(id, url);
  };

  const loadThumbnail = (id: string, holder: HTMLElement): void => {
    const attach = (url: string): void => {
      const image = document.createElement("img");
      image.alt = "";
      image.draggable = false;
      image.src = url;
      holder.replaceChildren(image);
    };
    const markMissing = (): void => {
      thumbFailures.add(id);
      holder.classList.add("missing");
      holder.textContent = t("history.thumb_missing");
    };
    const cached = thumbUrls.get(id);
    if (cached !== undefined) {
      attach(cached);
      return;
    }
    if (thumbFailures.has(id)) {
      markMissing();
      return;
    }
    void invoke<ArrayBuffer>("get_history_thumbnail", { id })
      .then((bytes) => {
        if (bytes.byteLength === 0) {
          markMissing();
          return;
        }
        const url = URL.createObjectURL(new Blob([bytes], { type: "image/png" }));
        rememberThumb(id, url);
        // 渲染之间 holder 可能已被换走,只有仍在树中的才写入。
        if (holder.isConnected) {
          attach(url);
        }
      })
      .catch(() => {
        // IPC 失败按暂缺展示但不进失败缓存,下次重绘仍可重试。
        if (holder.isConnected) {
          holder.classList.add("missing");
          holder.textContent = t("history.thumb_missing");
        }
      });
  };

  const savedNote = (id: string): string =>
    lastPayload?.entries.find((entry) => entry.id === id)?.note ?? "";

  // 与后端 sanitize_note 一致：控制字符去掉，换行和制表符变成空格，再去掉两端空白。
  // 只含空白的备注存下来会变成空字符串。先整理再比较，避免提示「已保存」后输入框却空了。
  const normalizeNote = (value: string): string => {
    let cleaned = "";
    for (const ch of value) {
      if (cleaned.length >= 500) {
        break;
      }
      if (ch === "\n" || ch === "\r" || ch === "\t") {
        cleaned += " ";
      } else if (/\p{Cc}/u.test(ch)) {
        continue;
      } else {
        cleaned += ch;
      }
    }
    return cleaned.trim();
  };

  // 单行备注超出输入框时，悬停用系统提示读全文。列表会裁掉自绘气泡。
  // 正在编辑时去掉提示，避免盖住光标。
  const syncNoteOverflowTitle = (input: HTMLInputElement): void => {
    if (document.activeElement === input || input.value.length === 0) {
      input.removeAttribute("title");
      return;
    }
    if (input.scrollWidth > input.clientWidth + 1) {
      input.title = input.value;
    } else {
      input.removeAttribute("title");
    }
  };

  const persistNote = async (id: string, draft: string): Promise<void> => {
    try {
      const payload = await invoke<HistoryListPayload>("set_history_note", { id, note: draft });
      const serverNote = payload.entries.find((entry) => entry.id === id)?.note ?? "";
      const pending = noteDrafts.get(id);
      if (pending === undefined || pending === serverNote) {
        noteDrafts.delete(id);
        render(payload);
        setStatusKey("history.note_saved");
        return;
      }
      render(payload);
    } catch (error) {
      noteDrafts.set(id, draft);
      setStatusText(errorMessage(error), true);
      if (lastPayload) {
        render(lastPayload);
      }
    }
  };

  const setActionFace = (button: HTMLButtonElement, icon: string, label: string): void => {
    button.innerHTML = icon;
    const name = document.createElement("span");
    name.className = "sr-only";
    name.textContent = label;
    button.append(name);
  };

  // 侧栏计数只看条目本身,不随其它筛选变动,读起来是这类一共有多少。
  const syncFilterNav = (entries: HistoryEntryView[]): void => {
    const now = Date.now();
    const setCount = (key: string, count: number): void => {
      const element = root.querySelector(`[data-filter-count="${key}"]`);
      if (element) {
        element.textContent = count > 0 ? String(count) : "";
      }
    };
    setCount("all", entries.length);
    setCount("favorites", entries.filter((entry) => entry.favorite).length);
    for (const { value } of TIME_FILTERS) {
      setCount(`time-${value}`, entries.filter((entry) => matchesTime(entry.createdAt, value, now)).length);
    }
    for (const { value } of MODE_FILTERS) {
      setCount(`mode-${value}`, entries.filter((entry) => entry.mode === value).length);
    }
    const press = (selector: string, pressed: boolean): void => {
      root.querySelector(selector)?.setAttribute("aria-pressed", String(pressed));
    };
    press("[data-filter-all]", timeRange === "all" && modeFilter === "all" && !favoritesOnly);
    press("[data-filter-favorites]", favoritesOnly);
    for (const { value } of TIME_FILTERS) {
      press(`[data-filter-time="${value}"]`, timeRange === value);
    }
    for (const { value } of MODE_FILTERS) {
      press(`[data-filter-mode="${value}"]`, modeFilter === value);
    }
  };

  const entryRow = (entry: HistoryEntryView, toolsEnabled: boolean): HTMLElement => {
    const row = document.createElement("article");
    row.className = "history-item";
    if (entry.imageMissing) {
      row.classList.add("is-missing");
    }
    if (entry.favorite && toolsEnabled) {
      row.classList.add("is-favorite");
    }
    row.dataset.entryId = entry.id;

    const holder = document.createElement("div");
    holder.className = "history-thumb";
    if (entry.thumbMissing) {
      holder.classList.add("missing");
      holder.textContent = t("history.thumb_missing");
    } else {
      if (!entry.imageMissing) {
        // 单击缩略图即再编辑。列表会裁掉自绘气泡，系统提示在滚动边缘仍可见。
        holder.classList.add("is-reedit");
        holder.title = t("history.reedit");
      }
      loadThumbnail(entry.id, holder);
    }

    const body = document.createElement("div");
    body.className = "history-body-text";
    const meta = document.createElement("div");
    meta.className = "history-meta";
    const time = document.createElement("div");
    time.className = "history-time";
    const formatted = formatTime(entry.createdAt);
    time.textContent = formatted.label;
    // 列表 overflow 会裁掉向下的自绘气泡。完整日期改走系统提示，贴在滚动区域边缘也能看见。
    const canReedit = !entry.imageMissing;
    time.title = canReedit ? `${formatted.title} · ${t("history.reedit")}` : formatted.title;
    const detail = document.createElement("div");
    detail.className = "history-size";
    const detailParts = [
      t("preview.zoom.dimensions", { width: entry.width, height: entry.height }),
    ];
    if (toolsEnabled && entry.mode) {
      const labelKey = modeLabelKey(entry.mode);
      if (labelKey) {
        detailParts.push(t(labelKey));
      }
    }
    detail.textContent = detailParts.join(" · ");
    if (canReedit) {
      meta.classList.add("is-reedit");
      detail.title = t("history.reedit");
    }
    meta.append(time, detail);
    if (entry.imageMissing) {
      const missing = document.createElement("div");
      missing.className = "history-missing-note";
      missing.textContent = t("history.image_missing");
      meta.append(missing);
    }
    body.append(meta);
    if (toolsEnabled) {
      const note = document.createElement("label");
      note.className = "history-note";
      const input = document.createElement("input");
      input.type = "text";
      input.className = "history-note-input";
      input.autocomplete = "off";
      input.maxLength = 500;
      input.dataset.noteId = entry.id;
      input.placeholder = t("history.note_placeholder");
      input.setAttribute("aria-label", t("history.note_label"));
      input.value = noteDrafts.get(entry.id) ?? entry.note;
      const limitEl = document.createElement("p");
      limitEl.className = "history-note-limit";
      limitEl.id = `history-note-limit-${entry.id.replace(/[^\w-]/g, "") || "row"}`;
      const noteAtLimit = (): boolean => input.value.length >= input.maxLength;
      // 写满后再敲不会进框。红字留在这一行下面，光标还在框里也能看见，不必等悬停。
      const syncNoteLimit = (): void => {
        const full = noteAtLimit();
        const wasHidden = limitEl.hidden;
        input.classList.toggle("is-full", full);
        limitEl.hidden = !full;
        limitEl.textContent = full ? t("history.note_limit", { max: input.maxLength }) : "";
        if (full) {
          input.setAttribute("aria-describedby", limitEl.id);
        } else {
          input.removeAttribute("aria-describedby");
        }
        if (document.activeElement === input) {
          input.removeAttribute("title");
        }
        // 列表底部写满时，红字在输入框下面，不滚一下会被列表裁掉。
        if (full && wasHidden && document.activeElement === input) {
          limitEl.scrollIntoView({ block: "nearest", inline: "nearest" });
        }
      };
      syncNoteLimit();
      input.addEventListener("beforeinput", (event) => {
        if (!noteAtLimit() || !event.inputType.startsWith("insert")) {
          return;
        }
        syncNoteLimit();
      });
      input.addEventListener("input", () => {
        noteDrafts.set(entry.id, input.value);
        syncNoteLimit();
      });
      input.addEventListener("keydown", (event) => {
        if (event.key === "Enter" && !event.isComposing) {
          event.preventDefault();
          input.blur();
        }
      });
      input.addEventListener("focus", () => {
        syncNoteLimit();
      });
      input.addEventListener("blur", () => {
        if (applyingDom) {
          return;
        }
        const draft = normalizeNote(input.value);
        if (input.value !== draft) {
          input.value = draft;
        }
        syncNoteLimit();
        syncNoteOverflowTitle(input);
        noteDrafts.delete(entry.id);
        if (draft === savedNote(entry.id)) {
          return;
        }
        void persistNote(entry.id, draft);
      });
      note.append(input, limitEl);
      body.append(note);
    }

    const media = document.createElement("div");
    media.className = "history-media";
    media.append(holder);
    const actions = document.createElement("div");
    actions.className = "history-actions";
    if (toolsEnabled) {
      const favorite = document.createElement("button");
      favorite.type = "button";
      favorite.className = entry.favorite
        ? "history-btn history-fav is-on"
        : "history-btn history-fav";
      favorite.dataset.entryAction = "favorite";
      favorite.setAttribute("aria-pressed", entry.favorite ? "true" : "false");
      favorite.disabled = busy;
      const favoriteLabel = t(entry.favorite ? "history.unfavorite" : "history.favorite");
      favorite.setAttribute("aria-label", favoriteLabel);
      favorite.title = favoriteLabel;
      favorite.innerHTML = icons.star;
      media.append(favorite);
    }
    const actionLabels: Array<[string, CatalogKey, string]> = [
      ["reedit", "history.reedit", icons.annotate],
      ["copy", "history.copy", icons.copy],
      ["pin", "history.pin", icons.pin],
      ["delete", "history.delete", icons.trash],
    ];
    for (const [action, labelKey, icon] of actionLabels) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "history-btn";
      button.dataset.entryAction = action;
      setActionFace(button, icon, t(labelKey));
      // 卡片上的操作是图标钮,名称同时挂成系统提示;列表会裁掉自绘气泡。
      button.title = t(labelKey);
      if (entry.imageMissing && action !== "delete") {
        button.dataset.missingDisabled = "true";
        // 真正 disabled 时，系统提示在 Chromium 里不会出现。用 aria-disabled
        // 挡住点击，悬停仍能看到原图缺失的原因。
        button.setAttribute("aria-disabled", "true");
        button.title = t("history.image_missing_title");
        if (busy) {
          button.disabled = true;
        }
      } else if (busy) {
        button.disabled = true;
      }
      actions.append(button);
    }

    media.append(actions);
    row.append(media, body);
    return row;
  };

  let copyFlashId: string | null = null;
  let copyFlashTimer = 0;
  const copyButtonFor = (id: string): HTMLButtonElement | null => {
    const row = listEl.querySelector(`[data-entry-id="${CSS.escape(id)}"]`);
    const button = row?.querySelector("[data-entry-action=copy]");
    return button instanceof HTMLButtonElement ? button : null;
  };
  const clearCopyFlash = (): void => {
    if (copyFlashTimer) {
      window.clearTimeout(copyFlashTimer);
      copyFlashTimer = 0;
    }
    if (copyFlashId) {
      const button = copyButtonFor(copyFlashId);
      if (button) {
        button.classList.remove("is-copied");
        setActionFace(button, icons.copy, t("history.copy"));
      }
    }
    copyFlashId = null;
  };
  const paintCopyFlash = (): void => {
    if (!copyFlashId) {
      return;
    }
    const button = copyButtonFor(copyFlashId);
    if (!button) {
      return;
    }
    button.classList.add("is-copied");
    setActionFace(button, icons.check, t("history.copy_done"));
  };
  const flashCopied = (id: string): void => {
    clearCopyFlash();
    copyFlashId = id;
    paintCopyFlash();
    copyFlashTimer = window.setTimeout(() => {
      copyFlashTimer = 0;
      const button = copyFlashId ? copyButtonFor(copyFlashId) : null;
      copyFlashId = null;
      if (button) {
        button.classList.remove("is-copied");
        setActionFace(button, icons.copy, t("history.copy"));
      }
    }, NOTICE_AUTO_HIDE_MS);
  };

  const render = (payload: HistoryListPayload): void => {
    lastPayload = payload;
    const toolsEnabled = payload.toolsEnabled;
    filtersEl.hidden = !toolsEnabled;
    searchWrapEl.hidden = !toolsEnabled;
    const filtersOn = filtersActive();
    if (!filtersOn && document.activeElement === clearFiltersEl) {
      searchEl.focus();
    }
    clearFiltersEl.hidden = !filtersOn;
    syncFilterNav(payload.entries);
    noticeEl.hidden = !payload.notice;
    noticeEl.textContent = payload.notice ?? "";
    const visible = visibleEntries(
      payload.entries,
      toolsEnabled,
      timeRange,
      modeFilter,
      noteQuery,
      favoritesOnly,
    );
    const active = document.activeElement;
    const activeNote =
      active instanceof HTMLInputElement && active.dataset.noteId ? active : null;
    const editingId = activeNote?.dataset.noteId ?? null;
    const selectionStart = activeNote?.selectionStart ?? null;
    // 焦点还原从备注输入框推广到行内按钮:重建前记下条目 id + 动作名,
    // 重建后重新定位并聚焦,键盘用户按 Enter 收藏后 Tab 序保持连续。
    // busy 中按钮被禁用导致焦点已被移走时,退回禁用前的快照。
    const activeAction = entryActionFocus(active) ?? (busy ? disabledFocus : null);
    // 滚动锚定:记下视口顶缘的第一行(列表与行同为 static,offsetTop 相对
    // 页面根,故用视口坐标比较),重建后把滚动位置对回该条目;条目被过滤
    // 掉时回退为原滚动位置。聚焦/截新图触发的整表刷新不再把浏览位置打回顶部。
    const prevScrollTop = listEl.scrollTop;
    const listTop = listEl.getBoundingClientRect().top;
    let anchorId: string | null = null;
    for (const child of listEl.children) {
      if (
        child instanceof HTMLElement &&
        child.dataset.entryId !== undefined &&
        child.getBoundingClientRect().top >= listTop
      ) {
        anchorId = child.dataset.entryId;
        break;
      }
    }
    applyingDom = true;
    try {
      listEl.replaceChildren();
      const now = Date.now();
      let currentGroup: CatalogKey | null = null;
      for (const entry of visible) {
        const group = groupKey(entry, toolsEnabled, now);
        if (group !== currentGroup) {
          currentGroup = group;
          const heading = document.createElement("h2");
          heading.className = "history-group";
          heading.textContent = t(group);
          listEl.append(heading);
        }
        listEl.append(entryRow(entry, toolsEnabled));
      }
      for (const input of listEl.querySelectorAll<HTMLInputElement>(".history-note-input")) {
        syncNoteOverflowTitle(input);
      }
    } finally {
      applyingDom = false;
    }
    if (anchorId !== null) {
      const anchorRow = listEl.querySelector<HTMLElement>(`[data-entry-id="${anchorId}"]`);
      if (anchorRow) {
        listEl.scrollTop += anchorRow.getBoundingClientRect().top - listEl.getBoundingClientRect().top;
      } else {
        listEl.scrollTop = prevScrollTop;
      }
    }
    if (editingId) {
      const next = listEl.querySelector<HTMLInputElement>(`[data-note-id="${editingId}"]`);
      if (next) {
        next.focus();
        if (selectionStart !== null) {
          next.setSelectionRange(selectionStart, selectionStart);
        }
      }
    } else if (activeAction) {
      const selector = `[data-entry-id="${activeAction.id}"] [data-entry-action="${activeAction.action}"]`;
      const restoreFocus = (): void => {
        const next = listEl.querySelector<HTMLButtonElement>(selector);
        if (next && !next.disabled) {
          next.focus();
        }
      };
      if (busy) {
        // busy 中重建的按钮暂为禁用(禁用按钮 focus 无效);本轮同步代码
        // (runAction finally 的 setBusy(false))结束后再还原。
        queueMicrotask(restoreFocus);
      } else {
        restoreFocus();
      }
    }
    const noHistory = payload.entries.length === 0;
    const noMatch = !noHistory && visible.length === 0;
    emptyEl.hidden = !(noHistory || noMatch);
    emptyTextEl.textContent = noMatch ? t("history.filter.empty") : t("history.empty");
    emptyClearEl.hidden = !noMatch;
    countEl.hidden = payload.entries.length === 0;
    countEl.textContent =
      toolsEnabled && filtersActive()
        ? t("history.count_filtered", { count: visible.length, total: payload.entries.length })
        : t("history.count", { count: payload.entries.length });
    const countText = countEl.textContent ?? "";
    if (
      countText.length > 0 &&
      countEl.clientWidth > 0 &&
      countEl.scrollWidth > countEl.clientWidth + 1
    ) {
      countEl.title = countText;
    } else {
      countEl.removeAttribute("title");
    }
    clearEl.disabled = busy || payload.entries.length === 0;
    if (payload.pendingUndo) {
      showUndo(payload.pendingUndo);
    } else {
      hideUndo();
    }
    paintCopyFlash();
  };

  const refresh = async (): Promise<void> => {
    try {
      render(await invoke<HistoryListPayload>("get_history"));
    } catch (error) {
      setStatusText(errorMessage(error), true);
    } finally {
      // 初始加载态只出现一次;后续静默刷新(聚焦/刷新信号)不再闪现。
      loadingEl.hidden = true;
    }
  };

  const performDelete = async (id: string): Promise<void> => {
    setBusy(true);
    // 删除的终态反馈由撤销条(「已删除 N 条记录。撤销」)承担,状态行清空。
    statusState = { key: null, text: "", isError: false };
    renderStatus();
    try {
      render(await invoke<HistoryListPayload>("delete_history_entry", { id }));
      noteDrafts.delete(id);
    } catch (error) {
      setStatusText(errorMessage(error), true);
    } finally {
      setBusy(false);
    }
  };

  const performClear = async (): Promise<void> => {
    setBusy(true);
    statusState = { key: null, text: "", isError: false };
    renderStatus();
    try {
      render(await invoke<HistoryListPayload>("clear_history"));
      noteDrafts.clear();
    } catch (error) {
      setStatusText(errorMessage(error), true);
    } finally {
      setBusy(false);
    }
  };

  const performUndo = async (): Promise<void> => {
    setBusy(true);
    hideUndo();
    try {
      render(await invoke<HistoryListPayload>("undo_history_delete"));
    } catch (error) {
      setStatusText(errorMessage(error), true);
      // 失败后按后端实际状态重绘(标记可能仍在窗口内)。
      await refresh();
    } finally {
      setBusy(false);
    }
  };

  const runAction = async (action: string, id: string, trigger?: HTMLElement): Promise<void> => {
    if (busy) {
      return;
    }
    if (action === "delete") {
      // 删除需二次确认:显示窗口内确认条,确认后再执行,不依赖 WebView 对话框。
      showConfirm({ kind: "delete", id }, trigger);
      return;
    }
    let copiedId: string | null = null;
    hideConfirm();
    setBusy(true);
    try {
      if (action === "copy") {
        await invoke("copy_history_entry", { id });
        setStatusKey("history.copied");
        copiedId = id;
      } else if (action === "pin") {
        await invoke("pin_history_entry", { id });
        setStatusKey("history.pinned");
      } else if (action === "reedit") {
        await invoke("reedit_history_entry", { id });
      } else if (action === "favorite") {
        const entry = lastPayload?.entries.find((item) => item.id === id);
        const favorite = !(entry?.favorite ?? false);
        render(await invoke<HistoryListPayload>("set_history_favorite", { id, favorite }));
        setStatusKey(favorite ? "history.favorited" : "history.unfavorited");
      }
    } catch (error) {
      setStatusText(errorMessage(error), true);
    } finally {
      setBusy(false);
    }
    if (copiedId) {
      flashCopied(copiedId);
    }
  };

  listEl.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    const button = target.closest("[data-entry-action]");
    if (button instanceof HTMLButtonElement) {
      if (button.disabled || button.getAttribute("aria-disabled") === "true") {
        return;
      }
      const row = button.closest("[data-entry-id]");
      const id = row instanceof HTMLElement ? row.dataset.entryId : undefined;
      const action = button.dataset.entryAction;
      if (!id || !action) {
        return;
      }
      void runAction(action, id, button);
      return;
    }
    // 缩略图用了指针光标和「再编辑」提示。单击就打开，不必再等第二次点击。
    const opener = target.closest(".history-thumb.is-reedit, .history-meta.is-reedit");
    if (!(opener instanceof HTMLElement)) {
      return;
    }
    const row = opener.closest("[data-entry-id]");
    if (!(row instanceof HTMLElement)) {
      return;
    }
    const reedit = row.querySelector<HTMLButtonElement>('[data-entry-action="reedit"]');
    const id = row.dataset.entryId;
    if (id && reedit && !reedit.disabled && reedit.getAttribute("aria-disabled") !== "true") {
      void runAction("reedit", id, reedit);
    }
  });

  // 时间和尺寸单击已经打开。行内空白处仍保留双击，避免和备注、按钮抢第一次点击。
  // 落在按钮或输入框上的双击不触发。
  listEl.addEventListener("dblclick", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    if (target.closest("button, input, select, textarea, a")) {
      return;
    }
    const row = target.closest("[data-entry-id]");
    if (!(row instanceof HTMLElement)) {
      return;
    }
    const reedit = row.querySelector<HTMLButtonElement>('[data-entry-action="reedit"]');
    const id = row.dataset.entryId;
    if (id && reedit && !reedit.disabled && reedit.getAttribute("aria-disabled") !== "true") {
      void runAction("reedit", id, reedit);
    }
  });

  const rerender = (): void => {
    if (lastPayload) {
      render(lastPayload);
    }
  };

  const resetFilters = (): void => {
    timeRange = "all";
    modeFilter = "all";
    favoritesOnly = false;
    noteQuery = "";
    searchEl.value = "";
    rerender();
  };

  // 侧栏筛选:时间与模式可叠加,再点一次取消;「全部截图」一键回到起点。
  filtersEl.addEventListener("click", (event) => {
    const button = event.target instanceof Element ? event.target.closest("button") : null;
    if (!(button instanceof HTMLButtonElement)) {
      return;
    }
    const { filterTime, filterMode } = button.dataset;
    if (button.hasAttribute("data-filter-all")) {
      timeRange = "all";
      modeFilter = "all";
      favoritesOnly = false;
    } else if (button.hasAttribute("data-filter-favorites")) {
      favoritesOnly = !favoritesOnly;
    } else if (filterTime) {
      timeRange = timeRange === filterTime ? "all" : (filterTime as TimeRange);
    } else if (filterMode) {
      modeFilter = modeFilter === filterMode ? "all" : (filterMode as ModeFilter);
    }
    rerender();
  });

  searchEl.addEventListener("input", () => {
    noteQuery = searchEl.value;
    rerender();
  });
  searchEl.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && searchEl.value.length > 0) {
      event.preventDefault();
      event.stopPropagation();
      searchEl.value = "";
      noteQuery = "";
      rerender();
    }
  });

  clearFiltersEl.addEventListener("click", () => {
    resetFilters();
  });
  emptyClearEl.addEventListener("click", () => {
    resetFilters();
  });

  clearEl.addEventListener("click", () => {
    if (busy) {
      return;
    }
    showConfirm({ kind: "clear" }, clearEl);
  });

  undoBtn.addEventListener("click", () => {
    if (busy) {
      return;
    }
    void performUndo();
  });

  confirmEl.addEventListener("keydown", (event) => {
    if (event.key !== "Tab") {
      return;
    }
    const items = [confirmAcceptEl, confirmCancelEl].filter((button) => !button.disabled);
    const first = items[0];
    const last = items[items.length - 1];
    if (!first || !last) {
      return;
    }
    const active = document.activeElement;
    if (event.shiftKey) {
      if (active === first || !confirmEl.contains(active)) {
        event.preventDefault();
        last.focus();
      }
    } else if (active === last || !confirmEl.contains(active)) {
      event.preventDefault();
      first.focus();
    }
  });

  confirmAcceptEl.addEventListener("click", () => {
    if (busy || !pendingConfirm) {
      return;
    }
    const pending = pendingConfirm;
    hideConfirm();
    if (pending.kind === "delete") {
      void performDelete(pending.id);
    } else {
      void performClear();
    }
  });

  confirmCancelEl.addEventListener("click", () => {
    hideConfirm();
  });

  // Ctrl+F 聚焦备注搜索(筛选开启时);焦点在任何输入控件内不抢。
  window.addEventListener("keydown", (event) => {
    if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) {
      return;
    }
    if (event.key.toLowerCase() !== "f" || filtersEl.hidden) {
      return;
    }
    const active = document.activeElement;
    if (active instanceof HTMLInputElement && active !== searchEl) {
      return;
    }
    event.preventDefault();
    searchEl.focus();
    searchEl.select();
  });

  // Esc 分层(R9 与 settings/guide/preview 一致):确认条打开时等同取消,
  // 输入框内先失焦,其余情况关闭历史窗;任何分支都不执行删除。
  window.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || event.defaultPrevented || event.isComposing || event.keyCode === 229) {
      return;
    }
    if (pendingConfirm) {
      if (!busy) {
        event.preventDefault();
        hideConfirm();
      }
      return;
    }
    const active = document.activeElement;
    if (
      active instanceof HTMLInputElement ||
      active instanceof HTMLTextAreaElement ||
      active instanceof HTMLSelectElement
    ) {
      event.preventDefault();
      active.blur();
      return;
    }
    event.preventDefault();
    void getCurrentWindow().close();
  });

  closeEl.addEventListener("click", () => {
    void getCurrentWindow().close();
  });

  // 窗口被截取流程隐藏后再次打开时,Rust 发来刷新信号,列表不会停留在旧数据。
  void listen("history-refresh", () => {
    void refresh();
  });
  // 设置里开关历史检索后,回到本窗口即按最新开关重绘,不必重启。
  void getCurrentWindow().onFocusChanged(({ payload: focused }) => {
    if (focused) {
      void refresh();
    }
  });

  void refresh();

  // 语言切换:重建动态文案(状态、确认条、列表时间/动作),静态标签由 main 应用。
  return () => {
    renderStatus();
    if (lastPayload) {
      render(lastPayload);
    }
    if (pendingConfirm) {
      confirmTextEl.textContent = confirmMessage(pendingConfirm);
      confirmAcceptEl.textContent = confirmAcceptLabel(pendingConfirm);
    }
  };
}
