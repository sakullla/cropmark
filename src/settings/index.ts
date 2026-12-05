import { REGION_TOOL_FIELDS, type RegionTools } from "./region-tools";
export { REGION_TOOL_FIELDS, type RegionTools } from "./region-tools";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { handleRadioGroupKeydown } from "../a11y";
import { autostartHelp, hotkeyErrorText } from "../errors";
import { NOTICE_AUTO_HIDE_MS } from "../feedback";
import { commandKeyLabel, currentLanguage, isApplePlatform, t, type CatalogKey } from "../i18n";
import { icons } from "../icons";
import {
  ACCENT_PRESETS,
  getAccent,
  getTheme,
  onThemeChanged,
  setAccent,
  setTheme,
  type AccentSetting,
  type ThemeSetting,
} from "../theme";
import "./settings.css";

export type CaptureMode = "region" | "window" | "fullscreen";

/// R8:热键行槽位 = 三种采集模式 + 可选的剪贴板贴图(默认未绑定)。
export type HotkeySlot = CaptureMode | "clipboardpin";

export interface Hotkeys {
  region: string;
  window: string;
  fullscreen: string;
  pinClipboard: string;
}

export interface HotkeyErrors {
  region: string | null;
  window: string | null;
  fullscreen: string | null;
  pinClipboard: string | null;
}

export interface AutostartState {
  enabled: boolean;
  message: string | null;
}

/// R9:采集普通选项(延时 + 包含鼠标指针 + 多屏全屏采集);默认值由后端给出,
/// 前端只渲染并回写,不自行决定默认。
export interface CaptureSettings {
  delaySeconds: number;
  captureCursor: boolean;
  multiMonitor: boolean;
  longCapture: boolean;
}

export interface HistorySettings {
  enabled: boolean;
  limit: number;
}

/// 与 Rust `BeautifyOptions` 一致;颜色在预览与 `beautify.rs` 各有一份。
export interface BeautifyOptions {
  preset: string;
  padding: number;
  radius: number;
  shadow: boolean;
}

/// R9:导出记忆与普通选项;`applyBeautify` / `useFilenameTemplate` 默认关闭,
/// 与精简前同名开关一致。
export interface ExportSettings {
  lastFormat: "png" | "jpeg" | "webp";
  lastDir: string | null;
  quality: "high" | "medium" | "low";
  beautify: BeautifyOptions;
  filenameTemplate: string;
  applyBeautify: boolean;
  useFilenameTemplate: boolean;
}

/// R9:贴图普通选项;默认关闭,与精简前同名开关一致。
export interface PinSettings {
  restore: boolean;
}

/// 更新检查普通选项;「启动时检查更新」默认开启,由后端给出默认值。
export interface UpdateSettings {
  checkOnStartup: boolean;
}

/// `check_for_updates` 的返回:与 Rust `UpdateStatus` 的 serde 形态一致。
export type UpdateStatusPayload =
  | { status: "upToDate"; current: string }
  | { status: "available"; current: string; latest: string; url: string };

/// 录屏开关、格式与帧率。开关默认关闭;新安装格式默认 MP4。
export type RecordingFormat = "gif" | "webp" | "mp4";
export type RecordingFps = 10 | 15 | 30;

export interface RecordingSettings {
  enabled: boolean;
  format: RecordingFormat;
  fps?: RecordingFps | null;
}

/// 选区工具开关。关闭只是不放进工具条，工具本身还在。
export interface TrayState {
  available: boolean;
  message: string | null;
}

export type LanguageSetting = "system" | "zh-CN" | "en";

/// R9:设置页载荷不再包含功能开关与标注工具表;普通选项随所属结构返回。
export interface UiSettings {
  hotkeys: Hotkeys;
  hotkeyErrors: HotkeyErrors;
  autostart: AutostartState;
  notice: string | null;
  capture: CaptureSettings;
  history: HistorySettings;
  export: ExportSettings;
  pin: PinSettings;
  update: UpdateSettings;
  recording: RecordingSettings;
  regionTools: RegionTools;
  tray: TrayState;
  language: string;
  resolvedLanguage: string;
}

/// 左侧导航:每个分类对应右侧一个独立面板,一屏内能看完一件事。
type SettingsSection =
  | "capture"
  | "shortcuts"
  | "recording"
  | "history"
  | "export"
  | "general"
  | "about";

const SECTIONS: SettingsSection[] = [
  "capture",
  "shortcuts",
  "recording",
  "history",
  "export",
  "general",
  "about",
];

/** 这些分类前画一条分隔:采集 / 产出 / 应用 三段。 */
const SECTION_BREAKS = new Set<SettingsSection>(["history", "general"]);

const SECTION_LABEL_KEY: Record<SettingsSection, CatalogKey> = {
  capture: "settings.capture.title",
  shortcuts: "settings.hotkeys.title",
  recording: "settings.recording.title",
  history: "settings.history.title",
  export: "settings.group.export",
  general: "settings.group.general",
  about: "settings.about.title",
};

const SECTION_ICON: Record<SettingsSection, string> = {
  capture: icons.capture,
  shortcuts: icons.keyboard,
  recording: icons.record,
  history: icons.history,
  export: icons.save,
  general: icons.sliders,
  about: icons.info,
};

const HOTKEY_LABEL_KEY: Record<HotkeySlot, CatalogKey> = {
  region: "settings.mode.region",
  window: "settings.mode.window",
  fullscreen: "settings.mode.fullscreen",
  clipboardpin: "settings.hotkeys.clipboard_pin_label",
};

const LANGUAGE_OPTIONS: Array<{ value: LanguageSetting; labelKey: CatalogKey }> = [
  { value: "system", labelKey: "language.system" },
  { value: "zh-CN", labelKey: "language.zh_cn" },
  { value: "en", labelKey: "language.en" },
];

const ACCENT_OPTIONS: Array<{ value: AccentSetting; labelKey: CatalogKey }> = [
  { value: "cobalt", labelKey: "settings.appearance.accent.cobalt" },
  { value: "iris", labelKey: "settings.appearance.accent.iris" },
  { value: "amber", labelKey: "settings.appearance.accent.amber" },
  { value: "jade", labelKey: "settings.appearance.accent.jade" },
  { value: "graphite", labelKey: "settings.appearance.accent.graphite" },
];

const TEMPLATE_TOKENS = ["{date}", "{time}", "{datetime}", "{mode}", "{seq}"] as const;

const DEFAULT_REGION_TOOLS: RegionTools = {
  arrow: true,
  rect: true,
  ellipse: true,
  highlighter: true,
  mosaic: true,
  text: true,
  number: false,
  spotlight: false,
  magnifier: false,
  bubble: false,
  sticker: false,
  erase: false,
  line: false,
  blur: false,
  pin: false,
  ocr: true,
  qr: false,
};

/** 搜索的最小单位:一行设置或一个工具组。 */
const SEARCH_ITEMS = ".setting-row, .hotkey-row, .setting-stack";

const HOTKEY_SLOTS: HotkeySlot[] = ["region", "window", "fullscreen", "clipboardpin"];

/// R3:录制格式选项;value 与 Rust `RecordFormat` 的 lowercase serde 值一致。
const RECORDING_FORMATS: Array<{ value: RecordingFormat; labelKey: CatalogKey }> = [
  { value: "gif", labelKey: "settings.recording.format.gif" },
  { value: "webp", labelKey: "settings.recording.format.webp" },
  { value: "mp4", labelKey: "settings.recording.format.mp4" },
];

const DEFAULT_RECORDING: RecordingSettings = { enabled: false, format: "mp4", fps: null };
const RECORDING_FPS: RecordingFps[] = [10, 15, 30];

const DEFAULT_BEAUTIFY: BeautifyOptions = {
  preset: "paper",
  padding: 32,
  radius: 16,
  shadow: true,
};

/// 与 `src-tauri/src/beautify.rs` 的 PRESETS 保持同序、同色。
const BEAUTIFY_PRESETS: Array<{ id: string; labelKey: CatalogKey; swatch: string }> = [
  { id: "paper", labelKey: "settings.export.preset.paper", swatch: "#f4f1ea" },
  { id: "slate", labelKey: "settings.export.preset.slate", swatch: "#334155" },
  { id: "ink", labelKey: "settings.export.preset.ink", swatch: "#0b1220" },
  { id: "dawn", labelKey: "settings.export.preset.dawn", swatch: "linear-gradient(to bottom right, #fde68a, #fb7185)" },
  { id: "ocean", labelKey: "settings.export.preset.ocean", swatch: "linear-gradient(to bottom right, #38bdf8, #1e3a8a)" },
  { id: "dusk", labelKey: "settings.export.preset.dusk", swatch: "linear-gradient(to bottom right, #312e81, #f472b6)" },
];

/// 设置页美化样张按比例缩小留白与圆角,真实截图通常比样张宽得多;上限避免样张被留白吃掉。
const SAMPLE_SCALE = 0.4;
const SAMPLE_MAX = 36;

interface ExportAppearance {
  beautify: BeautifyOptions;
  filenameTemplate: string;
  applyBeautify: boolean;
  useFilenameTemplate: boolean;
}

function clampInt(value: number, min: number, max: number, fallback: number): number {
  if (!Number.isFinite(value)) {
    return fallback;
  }
  return Math.min(max, Math.max(min, Math.round(value)));
}

function hotkeyValue(hotkeys: Hotkeys, slot: HotkeySlot): string {
  return slot === "clipboardpin" ? hotkeys.pinClipboard : hotkeys[slot];
}

function hotkeyError(errors: HotkeyErrors, slot: HotkeySlot): string | null {
  return slot === "clipboardpin" ? errors.pinClipboard : errors[slot];
}

function switchMarkup(dataset: string, value: string, labelId: string, enabled: boolean): string {
  return `<button type="button" class="switch" data-${dataset}="${value}" role="switch" aria-checked="${enabled ? "true" : "false"}" aria-labelledby="${labelId}"><span class="knob"></span></button>`;
}

export function mountSettings(root: HTMLElement): () => void {
  // R8:宽版两栏布局;导航固定,右侧面板独立滚动。所有设置项与默认值保留,
  // R9 移除的功能/工具开关不再出现,五项普通选项以开关行呈现。
  root.innerHTML = `
    <div class="shell">
      <main class="settings-body">
        <aside class="settings-sidebar">
        <div class="settings-sidebar-head" data-tauri-drag-region>
          <span class="mark" aria-hidden="true" data-tauri-drag-region></span>
          <span class="settings-sidebar-brand" data-tauri-drag-region>Cropmark</span>
        </div>
        <label class="settings-search">
          ${icons.search}
          <input type="search" data-settings-search autocomplete="off" spellcheck="false" data-i18n-placeholder="settings.search.placeholder" data-i18n-aria-label="settings.search.placeholder" placeholder="${t("settings.search.placeholder")}" aria-label="${t("settings.search.placeholder")}" />
          <kbd class="search-kbd" aria-hidden="true">${isApplePlatform() ? `${commandKeyLabel()}F` : `${commandKeyLabel()}+F`}</kbd>
        </label>
        <nav class="settings-nav" role="tablist" aria-orientation="vertical" data-settings-nav data-i18n-aria-label="settings.nav.aria_label" aria-label="设置分类">
          ${SECTIONS.map(
            (section, index) => `
            ${SECTION_BREAKS.has(section) ? `<span class="settings-nav-sep" role="presentation"></span>` : ""}
            <button type="button" class="settings-nav-item" role="tab" id="settings-tab-${section}" aria-controls="settings-panel-${section}" aria-selected="${index === 0 ? "true" : "false"}" tabindex="${index === 0 ? 0 : -1}" data-section="${section}"><span class="settings-nav-icon" aria-hidden="true">${SECTION_ICON[section]}</span><span class="settings-nav-label" data-i18n="${SECTION_LABEL_KEY[section]}">${t(SECTION_LABEL_KEY[section])}</span></button>`,
          ).join("")}
        </nav>
        <div class="settings-nav-footer" aria-hidden="true">
          <span class="settings-nav-dot"></span>
          <span class="settings-nav-status" data-i18n="settings.nav.footer_status">${t("settings.nav.footer_status")}</span>
          <span class="settings-nav-version" data-version-nav></span>
        </div>
        </aside>
        <div class="settings-main">
          <header class="settings-topbar" data-tauri-drag-region>
            <button type="button" class="icon-btn" data-action="close" data-i18n-aria-label="settings.close" aria-label="关闭">${icons.close}</button>
          </header>
          <p class="notice" role="alert" hidden></p>
          <p class="notice invoke-notice" data-invoke-notice role="alert" hidden></p>
          <p class="notice notice-info tray-notice" data-tray-notice role="status" hidden></p>
          <p class="notice notice-success" data-saved-notice role="status" hidden></p>
          <div class="settings-panels" data-settings-panels>
            <section class="settings-panel" role="tabpanel" id="settings-panel-capture" aria-labelledby="settings-tab-capture" data-panel="capture">
              <header class="settings-panel-head">
                <h1 id="group-capture-title" data-i18n="settings.capture.title">截图</h1>
                <p class="settings-panel-lead" data-i18n="settings.capture.lead">截图时的行为，以及选区工具条里出现哪些工具。</p>
              </header>
              <section class="block" aria-labelledby="group-capture-title">
                <div class="group">
                  <div class="setting-row">
                    <div>
                      <div class="label" id="delay-label" data-i18n="settings.capture.delay_label">延时秒数</div>
                      <p class="hint" data-i18n="settings.capture.delay_hint">0–60 秒，热键与托盘截取按此倒计时；0 为立即截取。</p>
                    </div>
                    <span class="input-wrap"><input type="number" class="number-input" data-capture="delay" min="0" max="60" step="1" inputmode="numeric" aria-labelledby="delay-label" aria-describedby="delay-error" /><span class="input-suffix" data-i18n="settings.unit.seconds">秒</span></span>
                  </div>
                  <p class="error" id="delay-error" data-capture-error role="alert" hidden></p>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="capture-cursor-label" data-i18n="settings.capture.cursor_label">包含鼠标指针</div>
                      <p class="hint" data-i18n="settings.capture.cursor_hint">采集瞬间把系统鼠标指针绘制进结果，仅当指针位于采集范围内；默认关闭。</p>
                    </div>
                    ${switchMarkup("capture-option", "captureCursor", "capture-cursor-label", false)}
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="multi-monitor-label" data-i18n="settings.capture.multi_monitor_label">多屏全屏采集</div>
                      <p class="hint" data-i18n="settings.capture.multi_monitor_hint">全屏采集可选择指定显示器或全部显示器拼接；关闭后只抓指针所在屏。</p>
                    </div>
                    ${switchMarkup("capture-option", "multiMonitor", "multi-monitor-label", true)}
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="long-capture-label" data-i18n="settings.capture.long_capture_label">长截图</div>
                      <p class="hint" data-i18n="settings.capture.long_capture_hint">开启后托盘和选区出现长截图入口。</p>
                    </div>
                    ${switchMarkup("capture-option", "longCapture", "long-capture-label", false)}
                  </div>
                </div>
              </section>
              <section class="block" aria-labelledby="region-tools-title">
                <div class="block-head">
                  <h2 id="region-tools-title" data-i18n="settings.region_tools.title">选区工具</h2>
                  <span class="block-meta" data-region-tools-count></span>
                  <button type="button" class="block-action" data-action="reset-region-tools" data-i18n="settings.region_tools.reset" hidden>恢复默认</button>
                </div>
                <p class="hint" data-i18n="settings.region_tools.hint">决定绘制工具、取字和二维码是否出现。贴图、复制、保存和取消始终保留。直线跟着箭头，模糊跟着马赛克。</p>
                <div class="group">
                  <div class="setting-stack">
                    <div class="choices tool-grid" data-region-tools role="group" aria-labelledby="region-tools-title"></div>
                  </div>
                </div>
              </section>
            </section>
            <section class="settings-panel" role="tabpanel" id="settings-panel-shortcuts" aria-labelledby="settings-tab-shortcuts" data-panel="shortcuts" hidden>
              <header class="settings-panel-head">
                <h1 id="hotkeys-title" data-i18n="settings.hotkeys.title">热键</h1>
                <p class="settings-panel-lead" data-i18n="settings.hotkeys.hint">点击热键按钮后按下新组合，Esc 取消；改动立即生效。</p>
              </header>
              <section class="block" aria-labelledby="hotkeys-title">
                <div class="group">
                  <div class="rows" data-hotkeys></div>
                </div>
              </section>
            </section>
            <section class="settings-panel" role="tabpanel" id="settings-panel-recording" aria-labelledby="settings-tab-recording" data-panel="recording" hidden>
              <header class="settings-panel-head">
                <h1 id="recording-title" data-i18n="settings.recording.title">录屏</h1>
                <p class="settings-panel-lead" data-i18n="settings.recording.lead">录制的入口、文件格式和帧率。</p>
              </header>
              <section class="block" aria-labelledby="recording-title">
                <div class="group">
                  <div class="setting-row">
                    <div>
                      <div class="label" id="recording-enabled-label" data-i18n="settings.recording.enabled_label">启用录屏</div>
                      <p class="hint" data-i18n="settings.recording.enabled_hint">开启后托盘与选区出现录屏入口，经延时与区域选择开始录制；关闭时没有入口，也不产生录制行为。录制文件不会进入截图历史。</p>
                    </div>
                    ${switchMarkup("recording-option", "enabled", "recording-enabled-label", false)}
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="recording-format-label" data-i18n="settings.recording.format_label">录制格式</div>
                      <p class="hint" data-i18n="settings.recording.format_hint">录制文件的保存格式；GIF 通用、WebP 体积更小、MP4 适合较长内容。</p>
                    </div>
                    <div class="choices segmented" data-recording-formats role="radiogroup" aria-labelledby="recording-format-label"></div>
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="recording-fps-label" data-i18n="settings.recording.fps_label">捕获帧率</div>
                      <p class="hint" data-i18n="settings.recording.fps_hint">只能选 10、15 或 30。没单独选过时，MP4 用 30，GIF 和 WebP 用 15；选定后三种格式都用这一档。</p>
                    </div>
                    <div class="choices segmented" data-recording-fps role="radiogroup" aria-labelledby="recording-fps-label"></div>
                  </div>
                </div>
                <p class="hint settings-group-note" data-recording-unavailable hidden data-i18n="settings.recording.unavailable">录屏关闭时没有录屏入口，格式和帧率不可用。</p>
              </section>
            </section>
            <section class="settings-panel" role="tabpanel" id="settings-panel-history" aria-labelledby="settings-tab-history" data-panel="history" hidden>
              <header class="settings-panel-head">
                <h1 id="history-title" data-i18n="settings.history.title">历史记录</h1>
                <p class="settings-panel-lead" data-i18n="settings.history.hint">截图完成后在本机保留最近记录，可重新复制、贴图或删除；数据只保存在本机。</p>
              </header>
              <section class="block" aria-labelledby="history-title">
                <div class="group">
                  <div class="setting-row">
                    <div>
                      <div class="label" id="history-enabled-label" data-i18n="settings.history.enabled_label">保留截图历史</div>
                      <p class="hint" data-i18n="settings.history.enabled_hint">关闭后不再新增记录；已有记录保留，可在历史窗口清空。</p>
                    </div>
                    ${switchMarkup("history", "enabled", "history-enabled-label", true)}
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="history-limit-label" data-i18n="settings.history.limit_label">记录上限</div>
                      <p class="hint" data-i18n="settings.history.limit_hint">5–200 条，超出上限时自动淘汰最旧记录。</p>
                    </div>
                    <span class="input-wrap"><input type="number" class="number-input" data-history="limit" min="5" max="200" step="1" inputmode="numeric" aria-labelledby="history-limit-label" aria-describedby="history-limit-error" /><span class="input-suffix" data-i18n="settings.unit.records">条</span></span>
                  </div>
                  <p class="error" id="history-limit-error" data-history-error role="alert" hidden></p>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="history-open-label" data-i18n="settings.history.open_label">浏览历史</div>
                      <p class="hint" data-i18n="settings.history.open_hint">打开历史窗口，按时间查看缩略图并重新复制、贴图或删除。</p>
                    </div>
                    <button type="button" class="choice" data-action="open-history" aria-labelledby="history-open-label" data-i18n="settings.history.open_button">打开历史记录</button>
                  </div>
                </div>
              </section>
            </section>
            <section class="settings-panel" role="tabpanel" id="settings-panel-export" aria-labelledby="settings-tab-export" data-panel="export" hidden>
              <header class="settings-panel-head">
                <h1 id="group-export-title" data-i18n="settings.group.export">导出</h1>
                <p class="settings-panel-lead" data-i18n="settings.export.lead">文件命名，以及复制和保存时套用的美化效果。</p>
              </header>
              <section class="block" aria-labelledby="beautify-title">
                <h2 id="beautify-title" data-i18n="settings.export.beautify_title">导出美化</h2>
                <p class="hint" data-i18n="settings.export.beautify_hint">开启「套用美化」后，预览、复制和保存使用下面的背景、留白、圆角与阴影；标注仍画在原始画面上。</p>
                <div class="group">
                  <div class="setting-row">
                    <div>
                      <div class="label" id="apply-beautify-label" data-i18n="settings.export.apply_label">套用美化</div>
                    </div>
                    ${switchMarkup("export-option", "applyBeautify", "apply-beautify-label", false)}
                  </div>
                  <div class="beautify-body setting-stack">
                    <div class="beautify-sample" data-beautify-sample aria-hidden="true"><div class="beautify-sample-frame"><div class="beautify-sample-shot"></div></div></div>
                    <div class="beautify-presets-field">
                      <div class="label" id="preset-label" data-i18n="settings.export.preset_label">背景</div>
                      <div class="choices" data-beautify-presets role="radiogroup" aria-labelledby="preset-label"></div>
                    </div>
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="padding-label" data-i18n="settings.export.padding_label">留白</div>
                      <p class="hint" data-i18n="settings.export.padding_hint">0–240 像素，输出四周各加这么多留白。</p>
                    </div>
                    <div class="range-control">
                      <input type="range" class="range-input" data-beautify-padding-range min="0" max="240" step="2" aria-labelledby="padding-label" />
                      <span class="input-wrap" data-tooltip-wrap><input type="number" class="number-input" data-beautify-padding min="0" max="240" step="1" inputmode="numeric" aria-labelledby="padding-label" aria-describedby="export-error" /><span class="input-suffix" data-i18n="settings.unit.px">像素</span></span>
                    </div>
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="radius-label" data-i18n="settings.export.radius_label">圆角</div>
                      <p class="hint" data-i18n="settings.export.radius_hint">0–160 像素。阴影边距由圆角推导。</p>
                    </div>
                    <div class="range-control">
                      <input type="range" class="range-input" data-beautify-radius-range min="0" max="160" step="2" aria-labelledby="radius-label" />
                      <span class="input-wrap" data-tooltip-wrap><input type="number" class="number-input" data-beautify-radius min="0" max="160" step="1" inputmode="numeric" aria-labelledby="radius-label" aria-describedby="export-error" /><span class="input-suffix" data-i18n="settings.unit.px">像素</span></span>
                    </div>
                  </div>
                  <p class="error" id="export-error" data-export-error role="alert" hidden></p>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="shadow-label" data-i18n="settings.export.shadow_label">阴影</div>
                      <p class="hint" data-i18n="settings.export.shadow_hint">在圆角外侧加一圈阴影。</p>
                    </div>
                    ${switchMarkup("beautify-shadow", "shadow", "shadow-label", true)}
                  </div>
                </div>
              </section>
              <section class="block" aria-labelledby="naming-title">
                <h2 id="naming-title" data-i18n="settings.section.naming">保存与命名</h2>
                <div class="group">
                  <div class="setting-row">
                    <div>
                      <div class="label" id="apply-template-label" data-i18n="settings.export.apply_template_label">套用文件名模板</div>
                      <p class="hint" data-i18n="settings.export.apply_template_hint">开启后保存对话框默认文件名按模板生成，非法字符自动替换，空模板回退 Cropmark 时间戳；关闭后使用现有默认命名。同名文件会另存为不覆盖的新路径。</p>
                    </div>
                    ${switchMarkup("export-option", "useFilenameTemplate", "apply-template-label", false)}
                  </div>
                  <div class="setting-stack">
                    <div class="label" id="template-label" data-i18n="settings.export.template_label">文件名模板</div>
                    <p class="hint" data-i18n="settings.export.template_hint">占位符：{date}、{time}、{datetime}、{mode}、{seq}。只影响本地保存的默认文件名。</p>
                    <span class="input-wrap template-wrap" data-tooltip-wrap><input type="text" class="number-input" data-filename-template maxlength="180" spellcheck="false" aria-labelledby="template-label" data-i18n-placeholder="settings.export.template_placeholder" placeholder="例如 shot_{date}_{mode}_{seq}" /></span>
                    <div class="template-tokens" data-template-tokens role="group" aria-labelledby="template-label">
                      ${TEMPLATE_TOKENS.map(
                        (token) =>
                          `<button type="button" class="template-token" data-insert-token="${token}" data-i18n-title="settings.export.template_insert_title" data-i18n-title-params='{"token":"${token}"}'>${token}</button>`,
                      ).join("")}
                    </div>
                    <p class="hint template-preview" data-template-preview></p>
                    <p class="error template-notice" id="template-notice" data-template-notice role="status" hidden></p>
                  </div>
                </div>
              </section>
            </section>
            <section class="settings-panel" role="tabpanel" id="settings-panel-general" aria-labelledby="settings-tab-general" data-panel="general" hidden>
              <header class="settings-panel-head">
                <h1 id="group-general-title" data-i18n="settings.group.general">通用</h1>
                <p class="settings-panel-lead" data-i18n="settings.general.lead">主题、语言与启动方式，按你的习惯来。</p>
              </header>
              <section class="block" aria-labelledby="appearance-title">
                <h2 id="appearance-title" data-i18n="settings.appearance.title">外观</h2>
                <div class="group">
                  <div class="setting-row">
                    <div>
                      <div class="label" id="theme-label" data-i18n="settings.appearance.label">主题</div>
                      <p class="hint" data-i18n="settings.appearance.hint">切换界面明暗主题。跟随系统会随系统设置自动变化。</p>
                    </div>
                    <div class="choices theme-choices" data-theme-choice role="radiogroup" aria-labelledby="theme-label">
                      <button type="button" class="choice" role="radio" data-theme-value="system" aria-checked="false" data-i18n="settings.appearance.system">跟随系统</button>
                      <button type="button" class="choice" role="radio" data-theme-value="light" aria-checked="false" data-i18n="settings.appearance.light">浅色</button>
                      <button type="button" class="choice" role="radio" data-theme-value="dark" aria-checked="false" data-i18n="settings.appearance.dark">深色</button>
                    </div>
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="accent-label" data-i18n="settings.appearance.accent_label">主题色</div>
                      <p class="hint" data-i18n="settings.appearance.accent_hint">调整主操作、选中态与品牌徽标的强调色，立即同步到全部窗口。</p>
                    </div>
                    <div class="choices accent-choices" data-accent-choice role="radiogroup" aria-labelledby="accent-label">
                      ${ACCENT_OPTIONS.map(
                        ({ value, labelKey }) =>
                          `<button type="button" class="choice accent-pill" role="radio" data-accent-value="${value}" aria-checked="false"><span class="accent-dot" aria-hidden="true"></span><span data-i18n="${labelKey}">${t(labelKey)}</span></button>`,
                      ).join("")}
                    </div>
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="language-label" data-i18n="settings.language.label">界面语言</div>
                      <p class="hint" data-i18n="settings.language.hint">切换后界面立即更新，无需重启；选择会跨会话保留。</p>
                    </div>
                    <div class="choices segmented" data-language role="radiogroup" aria-labelledby="language-label">
                      ${LANGUAGE_OPTIONS.map(
                        ({ value, labelKey }) =>
                          `<button type="button" class="choice" role="radio" data-language-value="${value}" aria-checked="false" data-i18n="${labelKey}">${t(labelKey)}</button>`,
                      ).join("")}
                    </div>
                  </div>
                </div>
              </section>
              <section class="block" aria-labelledby="autostart-title">
                <h2 id="autostart-title" data-i18n="settings.autostart.title">开机启动</h2>
                <div class="group">
                  <div class="autostart-row setting-row">
                    <div>
                      <div class="label" id="autostart-label" data-i18n="settings.autostart.label">登录时运行</div>
                      <p class="hint autostart-help"></p>
                    </div>
                    <button type="button" class="switch" data-action="autostart" role="switch" aria-checked="false" aria-labelledby="autostart-label">
                      <span class="knob"></span>
                    </button>
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="update-startup-label" data-i18n="settings.update.startup_label">启动时检查更新</div>
                      <p class="hint" data-i18n="settings.update.startup_hint">启动后静默连接 GitHub 检查新版本；发现新版本时托盘出现下载入口，检查失败只记日志。</p>
                    </div>
                    ${switchMarkup("update-option", "checkOnStartup", "update-startup-label", true)}
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="pin-restore-label" data-i18n="settings.pin.restore_label">重启后恢复贴图</div>
                      <p class="hint" data-i18n="settings.pin.restore_hint">重启后恢复仍存在的贴图及其位置、尺寸与变换；已关闭的贴图不会重现。</p>
                    </div>
                    ${switchMarkup("pin-option", "restore", "pin-restore-label", false)}
                  </div>
                </div>
              </section>
              <section class="block" aria-labelledby="help-title">
                <h2 id="help-title" data-i18n="settings.help.title">使用帮助</h2>
                <div class="group">
                  <div class="setting-row">
                    <div>
                      <div class="label" id="help-label" data-i18n="settings.help.label">快捷键与功能</div>
                      <p class="hint" data-i18n="settings.help.hint">查看与首次引导相同的说明，可随时再次打开。</p>
                    </div>
                    <button type="button" class="choice" data-action="open-guide" aria-labelledby="help-label" data-i18n="settings.help.button">打开</button>
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="logs-label" data-i18n="settings.logs.label">日志文件</div>
                      <p class="hint" data-i18n="settings.logs.hint">诊断记录写在本机该文件；同目录的 crash.log 只在发生 panic 时追加。日志不含图像、剪贴板内容或识别文字。</p>
                      <p class="hint" data-log-path>—</p>
                    </div>
                    <button type="button" class="choice" data-action="open-logs" aria-labelledby="logs-label" data-i18n="settings.logs.button">打开</button>
                  </div>
                </div>
              </section>
            </section>
            <section class="settings-panel" role="tabpanel" id="settings-panel-about" aria-labelledby="settings-tab-about" data-panel="about" hidden>
              <header class="settings-panel-head">
                <h1 id="about-title" data-i18n="settings.about.title">关于</h1>
                <p class="settings-panel-lead" data-i18n="settings.about.lead">关于 Cropmark 与本地运行状态。</p>
              </header>
              <section class="block about" aria-labelledby="about-title">
                <div class="group">
                  <div class="about-hero">
                    <span class="mark" aria-hidden="true"></span>
                    <div class="about-hero-text">
                      <p class="about-name">Cropmark</p>
                      <p class="hint" data-i18n="settings.about.hint">独立系统截图工具，界面与托盘只使用 Cropmark 名称与图标。</p>
                    </div>
                  </div>
                </div>
              </section>
              <section class="block">
                <div class="group">
                  <div class="setting-row">
                    <div>
                      <div class="label" id="about-version-label" data-i18n="settings.about.version_label">版本</div>
                    </div>
                    <span class="about-version" data-version>—</span>
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="about-update-label" data-i18n="settings.update.check_label">检查更新</div>
                      <p class="hint" data-i18n="settings.update.check_hint">连接 GitHub 比对最新发布版本；仅读取版本号，不上传任何数据。</p>
                      <p class="hint" data-update-status hidden></p>
                    </div>
                    <div class="choices" role="group" aria-labelledby="about-update-label">
                      <button type="button" class="choice" data-action="check-updates" data-i18n="settings.update.button">检查更新</button>
                      <button type="button" class="choice" data-action="open-release" hidden data-i18n="settings.update.open_button">下载并安装</button>
                    </div>
                  </div>
                  <div class="setting-row">
                    <div>
                      <div class="label" id="quit-label" data-i18n="settings.about.quit_label">退出 Cropmark</div>
                      <p class="hint" data-i18n="settings.about.quit_hint">结束应用并停止热键；有托盘时也可从托盘菜单退出。</p>
                    </div>
                    <button type="button" class="choice danger" data-action="quit" aria-labelledby="quit-label" aria-live="polite" data-i18n="settings.about.quit_button">退出</button>
                  </div>
                </div>
              </section>
            </section>
            <p class="settings-search-empty" data-search-empty hidden data-i18n="settings.search.empty">没有匹配的设置</p>
          </div>
        </div>
      </main>
    </div>
  `;

  const noticeEl = root.querySelector(".notice");
  const searchEl = root.querySelector("[data-settings-search]");
  const searchEmptyEl = root.querySelector("[data-search-empty]");
  const invokeNoticeEl = root.querySelector("[data-invoke-notice]");
  const trayNoticeEl = root.querySelector("[data-tray-notice]");
  const savedNoticeEl = root.querySelector("[data-saved-notice]");
  const navRoot = root.querySelector("[data-settings-nav]");
  const panelsRoot = root.querySelector("[data-settings-panels]");
  const hotkeyRoot = root.querySelector("[data-hotkeys]");
  const helpEl = root.querySelector(".autostart-help");
  const switchEl = root.querySelector("[data-action=autostart]");
  const closeEl = root.querySelector("[data-action=close]");
  const delayEl = root.querySelector("[data-capture=delay]");
  const delayErrorEl = root.querySelector("[data-capture-error]");
  const captureCursorEl = root.querySelector("[data-capture-option=captureCursor]");
  const multiMonitorEl = root.querySelector("[data-capture-option=multiMonitor]");
  const longCaptureEl = root.querySelector("[data-capture-option=longCapture]");
  const historyEnabledEl = root.querySelector("[data-history=enabled]");
  const historyLimitEl = root.querySelector("[data-history=limit]");
  const historyErrorEl = root.querySelector("[data-history-error]");
  const historyOpenEl = root.querySelector("[data-action=open-history]");
  const useFilenameTemplateEl = root.querySelector("[data-export-option=useFilenameTemplate]");
  const templateEl = root.querySelector("[data-filename-template]");
  const templateTokensEl = root.querySelector("[data-template-tokens]");
  const templatePreviewEl = root.querySelector("[data-template-preview]");
  const templateNoticeEl = root.querySelector("[data-template-notice]");
  const applyBeautifyEl = root.querySelector("[data-export-option=applyBeautify]");
  const presetRoot = root.querySelector("[data-beautify-presets]");
  const paddingRangeEl = root.querySelector("[data-beautify-padding-range]");
  const paddingEl = root.querySelector("[data-beautify-padding]");
  const radiusRangeEl = root.querySelector("[data-beautify-radius-range]");
  const radiusEl = root.querySelector("[data-beautify-radius]");
  const exportErrorEl = root.querySelector("[data-export-error]");
  const shadowEl = root.querySelector("[data-beautify-shadow=shadow]");
  const pinRestoreEl = root.querySelector("[data-pin-option=restore]");
  const updateStartupEl = root.querySelector("[data-update-option=checkOnStartup]");
  const recordingEnabledEl = root.querySelector("[data-recording-option=enabled]");
  const recordingFormatsEl = root.querySelector("[data-recording-formats]");
  const recordingFpsEl = root.querySelector("[data-recording-fps]");
  const recordingUnavailableEl = root.querySelector("[data-recording-unavailable]");
  const regionToolsEl = root.querySelector("[data-region-tools]");
  const regionToolsCountEl = root.querySelector("[data-region-tools-count]");
  const resetRegionToolsEl = root.querySelector("[data-action=reset-region-tools]");
  const openGuideEl = root.querySelector("[data-action=open-guide]");
  const logPathEl = root.querySelector("[data-log-path]");
  const openLogsEl = root.querySelector("[data-action=open-logs]");
  const quitEl = root.querySelector("[data-action=quit]");
  const updateCheckEl = root.querySelector("[data-action=check-updates]");
  const updateOpenEl = root.querySelector("[data-action=open-release]");
  const updateStatusEl = root.querySelector("[data-update-status]");
  const languageRoot = root.querySelector("[data-language]");
  const themeRoot = root.querySelector("[data-theme-choice]");
  const accentRoot = root.querySelector("[data-accent-choice]");
  const versionEl = root.querySelector("[data-version]");
  if (
    !(noticeEl instanceof HTMLElement) ||
    !(searchEl instanceof HTMLInputElement) ||
    !(searchEmptyEl instanceof HTMLElement) ||
    !(invokeNoticeEl instanceof HTMLElement) ||
    !(trayNoticeEl instanceof HTMLElement) ||
    !(savedNoticeEl instanceof HTMLElement) ||
    !(navRoot instanceof HTMLElement) ||
    !(panelsRoot instanceof HTMLElement) ||
    !(hotkeyRoot instanceof HTMLElement) ||
    !(helpEl instanceof HTMLElement) ||
    !(switchEl instanceof HTMLButtonElement) ||
    !(closeEl instanceof HTMLButtonElement) ||
    !(delayEl instanceof HTMLInputElement) ||
    !(delayErrorEl instanceof HTMLElement) ||
    !(captureCursorEl instanceof HTMLButtonElement) ||
    !(multiMonitorEl instanceof HTMLButtonElement) ||
    !(longCaptureEl instanceof HTMLButtonElement) ||
    !(historyEnabledEl instanceof HTMLButtonElement) ||
    !(historyLimitEl instanceof HTMLInputElement) ||
    !(historyErrorEl instanceof HTMLElement) ||
    !(historyOpenEl instanceof HTMLButtonElement) ||
    !(useFilenameTemplateEl instanceof HTMLButtonElement) ||
    !(templateEl instanceof HTMLInputElement) ||
    !(templateTokensEl instanceof HTMLElement) ||
    !(templatePreviewEl instanceof HTMLElement) ||
    !(templateNoticeEl instanceof HTMLElement) ||
    !(applyBeautifyEl instanceof HTMLButtonElement) ||
    !(presetRoot instanceof HTMLElement) ||
    !(paddingRangeEl instanceof HTMLInputElement) ||
    !(paddingEl instanceof HTMLInputElement) ||
    !(radiusRangeEl instanceof HTMLInputElement) ||
    !(radiusEl instanceof HTMLInputElement) ||
    !(exportErrorEl instanceof HTMLElement) ||
    !(shadowEl instanceof HTMLButtonElement) ||
    !(pinRestoreEl instanceof HTMLButtonElement) ||
    !(recordingEnabledEl instanceof HTMLButtonElement) ||
    !(recordingFormatsEl instanceof HTMLElement) ||
    !(recordingFpsEl instanceof HTMLElement) ||
    !(recordingUnavailableEl instanceof HTMLElement) ||
    !(regionToolsEl instanceof HTMLElement) ||
    !(regionToolsCountEl instanceof HTMLElement) ||
    !(resetRegionToolsEl instanceof HTMLButtonElement) ||
    !(openGuideEl instanceof HTMLButtonElement) ||
    !(logPathEl instanceof HTMLElement) ||
    !(openLogsEl instanceof HTMLButtonElement) ||
    !(quitEl instanceof HTMLButtonElement) ||
    !(updateStartupEl instanceof HTMLButtonElement) ||
    !(updateCheckEl instanceof HTMLButtonElement) ||
    !(updateOpenEl instanceof HTMLButtonElement) ||
    !(updateStatusEl instanceof HTMLElement) ||
    !(languageRoot instanceof HTMLElement) ||
    !(themeRoot instanceof HTMLElement) ||
    !(accentRoot instanceof HTMLElement)
  ) {
    return () => undefined;
  }

  let recording: HotkeySlot | null = null;
  // 录制中已按住的修饰键(按键顺序归一):按钮实时回显已按下的组合,
  // 避免按下修饰键期间看起来像没有反应。
  let heldModifiers: string[] = [];
  let applying = false;
  // 写回进行中只标识发起控件:aria-busy 只标被操作的开关(共享可视态
  // app.css button[aria-busy]),不再让全页开关集体闪灰,读屏也只播报
  // 正在操作的控件;其余开关的交互阻断仍由各 handler 的 applying 守卫保证。
  const setApplying = (value: boolean, source?: HTMLButtonElement | null): void => {
    applying = value;
    if (!source) {
      if (!value) {
        queueMicrotask(drainDeferredClicks);
      }
      return;
    }
    if (value) {
      source.setAttribute("aria-busy", "true");
    } else {
      source.removeAttribute("aria-busy");
      queueMicrotask(drainDeferredClicks);
    }
  };
  // 输入框失焦会先开始保存，紧接着的那下点击会撞上 applying 被丢掉。
  // 先排进队列，这次保存结束再补点一次，开关和选项不会没反应。
  const deferredClicks: Array<() => void> = [];
  const replayClick = (control: HTMLElement): void => {
    deferredClicks.push(() => {
      if (!control.isConnected) {
        return;
      }
      if (control instanceof HTMLButtonElement && control.disabled) {
        return;
      }
      control.click();
    });
  };
  const drainDeferredClicks = (): void => {
    if (applying) {
      return;
    }
    const next = deferredClicks.shift();
    if (!next) {
      return;
    }
    next();
    if (!applying) {
      drainDeferredClicks();
    }
  };
  // 保存还没结束时，失焦提交先记下草稿再排队。刷新不能把框里的新内容盖回旧值。
  const fieldDrafts = new Map<HTMLInputElement, string>();
  const rememberFieldDraft = (input: HTMLInputElement): void => {
    fieldDrafts.set(input, input.value);
  };
  const deferUntilIdle = (action: () => void): void => {
    if (applying) {
      deferredClicks.push(action);
      return;
    }
    action();
  };
  const commitFieldWhenIdle = (input: HTMLInputElement, commit: () => void): void => {
    rememberFieldDraft(input);
    deferUntilIdle(() => {
      if (document.activeElement === input) {
        return;
      }
      const pending = fieldDrafts.get(input);
      if (pending !== undefined) {
        input.value = pending;
      }
      commit();
    });
  };
  const showFieldValue = (
    input: HTMLInputElement,
    saved: string,
    matchesSaved: (draft: string) => boolean,
  ): boolean => {
    const draft = fieldDrafts.get(input);
    if (draft !== undefined && matchesSaved(draft) && input.getAttribute("aria-invalid") !== "true") {
      fieldDrafts.delete(input);
    }
    if (document.activeElement === input) {
      return false;
    }
    const pending = fieldDrafts.get(input);
    if (pending !== undefined) {
      input.value = pending;
      return false;
    }
    if (input.getAttribute("aria-invalid") === "true") {
      return false;
    }
    input.value = saved;
    return true;
  };
  let lastSettings: UiSettings | null = null;
  let section: SettingsSection = "capture";
  let captureSettings: CaptureSettings = {
    delaySeconds: 0,
    captureCursor: false,
    multiMonitor: true,
    longCapture: false,
  };
  let historySettings: HistorySettings = {
    enabled: true,
    limit: 20,
  };
  let exportAppearance: ExportAppearance = {
    beautify: { ...DEFAULT_BEAUTIFY },
    filenameTemplate: "",
    applyBeautify: false,
    useFilenameTemplate: false,
  };
  let pinSettings: PinSettings = { restore: false };
  let updateSettings: UpdateSettings = { checkOnStartup: true };
  // 手动检查的结果缓存:语言切换后 refresh() 重渲染时按当前语言重写状态行。
  type UpdateCheckResult =
    | { kind: "available"; version: string }
    | { kind: "uptodate"; version: string }
    | { kind: "failed"; detail: string };
  let updateCheckResult: UpdateCheckResult | null = null;
  let recordingSettings: RecordingSettings = { ...DEFAULT_RECORDING };
  let regionTools: RegionTools = {
    arrow: true,
    rect: true,
    ellipse: true,
    highlighter: true,
    mosaic: true,
    text: true,
    number: false,
    spotlight: false,
    magnifier: false,
    bubble: false,
    sticker: false,
    erase: false,
    line: false,
    blur: false,
    pin: false,
    ocr: true,
    qr: false,
  };

  const syncSwitch = (button: HTMLButtonElement, on: boolean): void => {
    button.setAttribute("aria-checked", on ? "true" : "false");
    button.classList.toggle("on", on);
  };

  // R8:导航与面板一一对应;切换只改选中态与 hidden,导航自身不随内容滚动。
  const selectSection = (next: SettingsSection, moveFocus = false): void => {
    section = next;
    navRoot.querySelectorAll<HTMLButtonElement>("[data-section]").forEach((button) => {
      const selected = button.dataset.section === next;
      button.setAttribute("aria-selected", selected ? "true" : "false");
      button.tabIndex = selected ? 0 : -1;
      if (selected && moveFocus) {
        button.focus();
      }
    });
    searchEl.value = "";
    applySearch();
    panelsRoot.scrollTop = 0;
  };

  // 搜索跨分类:命中的行留下,其余收起;分类标题保留作路标。小节标题命中时整节都算。
  const applySearch = (): void => {
    const query = searchEl.value.trim().toLocaleLowerCase();
    const searching = query.length > 0;
    root.dataset.searching = searching ? "true" : "false";
    let total = 0;
    panelsRoot.querySelectorAll<HTMLElement>("[data-panel]").forEach((panel) => {
      let panelHits = 0;
      panel.querySelectorAll<HTMLElement>(".block").forEach((block) => {
        const heading = block.querySelector("h2")?.textContent?.toLocaleLowerCase() ?? "";
        const headingHit = searching && heading.includes(query);
        let blockHits = 0;
        block.querySelectorAll<HTMLElement>(SEARCH_ITEMS).forEach((item) => {
          const hit =
            !searching ||
            headingHit ||
            (item.textContent ?? "").toLocaleLowerCase().includes(query);
          item.classList.toggle("is-search-miss", !hit);
          blockHits += hit ? 1 : 0;
        });
        block.classList.toggle("is-search-miss", searching && blockHits === 0);
        panelHits += blockHits;
      });
      panel.hidden = searching ? panelHits === 0 : panel.dataset.panel !== section;
      total += panelHits;
    });
    searchEmptyEl.hidden = !searching || total > 0;
  };

  searchEl.addEventListener("input", () => {
    applySearch();
    panelsRoot.scrollTop = 0;
  });
  searchEl.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && searchEl.value.length > 0) {
      event.preventDefault();
      event.stopPropagation();
      searchEl.value = "";
      applySearch();
    }
  });

  navRoot.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    const button = target.closest("[data-section]");
    if (!(button instanceof HTMLButtonElement)) {
      return;
    }
    const next = button.dataset.section as SettingsSection | undefined;
    if (next && SECTIONS.includes(next) && (next !== section || searchEl.value.length > 0)) {
      selectSection(next);
    }
  });
  navRoot.addEventListener("keydown", (event) => {
    const keys = ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End"];
    if (!keys.includes(event.key)) {
      return;
    }
    event.preventDefault();
    const currentIndex = SECTIONS.indexOf(section);
    let nextIndex: number;
    if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = SECTIONS.length - 1;
    } else {
      const delta = event.key === "ArrowUp" || event.key === "ArrowLeft" ? -1 : 1;
      nextIndex = (currentIndex + delta + SECTIONS.length) % SECTIONS.length;
    }
    selectSection(SECTIONS[nextIndex], true);
  });

  const revealWhileEditing = (element: HTMLElement, wasHidden: boolean, field: HTMLElement): void => {
    if (wasHidden && document.activeElement === field) {
      element.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
  };

  const showDelayError = (message: string): void => {
    const wasHidden = delayErrorEl.hidden;
    delayErrorEl.hidden = false;
    delayErrorEl.textContent = message;
    delayEl.setAttribute("aria-invalid", "true");
    revealWhileEditing(delayErrorEl, wasHidden, delayEl);
  };

  const clearDelayError = (): void => {
    delayErrorEl.hidden = true;
    delayErrorEl.textContent = "";
    delayEl.removeAttribute("aria-invalid");
  };

  const renderCapture = (capture: CaptureSettings): void => {
    captureSettings = capture;
    // 焦点还在框里、标红，或保存进行中已经改过的草稿，都不要盖回已保存的秒数。
    const delaySaved = String(capture.delaySeconds);
    if (showFieldValue(delayEl, delaySaved, (draft) => draft.trim() === delaySaved)) {
      clearDelayError();
    }
    syncSwitch(captureCursorEl, capture.captureCursor);
    syncSwitch(multiMonitorEl, capture.multiMonitor);
    syncSwitch(longCaptureEl, capture.longCapture);
  };

  const renderRegionTools = (tools: RegionTools): void => {
    regionTools = tools;
    const active =
      document.activeElement instanceof HTMLButtonElement
        ? (document.activeElement.dataset.regionTool ?? null)
        : null;
    regionToolsEl.replaceChildren();
    let enabledCount = 0;
    let matchesDefaults = true;
    for (const field of REGION_TOOL_FIELDS) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "choice";
      button.dataset.regionTool = field.id;
      const name = document.createElement("span");
      name.className = "tool-grid-label";
      name.textContent = t(field.labelKey);
      const check = document.createElement("span");
      check.className = "tool-grid-check";
      check.setAttribute("aria-hidden", "true");
      check.innerHTML = icons.check;
      button.innerHTML = icons[field.id];
      button.append(name, check);
      const on = tools[field.id];
      if (on) {
        enabledCount += 1;
      }
      if (on !== DEFAULT_REGION_TOOLS[field.id]) {
        matchesDefaults = false;
      }
      button.setAttribute("aria-pressed", on ? "true" : "false");
      button.classList.toggle("selected", on);
      regionToolsEl.append(button);
    }
    regionToolsCountEl.textContent = t("settings.region_tools.count", {
      enabled: enabledCount,
      total: REGION_TOOL_FIELDS.length,
    });
    resetRegionToolsEl.hidden = matchesDefaults;
    if (active) {
      regionToolsEl.querySelector<HTMLButtonElement>(`[data-region-tool="${active}"]`)?.focus();
    }
  };

  const showHistoryError = (message: string): void => {
    const wasHidden = historyErrorEl.hidden;
    historyErrorEl.hidden = false;
    historyErrorEl.textContent = message;
    historyLimitEl.setAttribute("aria-invalid", "true");
    revealWhileEditing(historyErrorEl, wasHidden, historyLimitEl);
  };

  const clearHistoryError = (): void => {
    historyErrorEl.hidden = true;
    historyErrorEl.textContent = "";
    historyLimitEl.removeAttribute("aria-invalid");
  };

  const renderHistory = (history: HistorySettings): void => {
    historySettings = history;
    const limitSaved = String(history.limit);
    if (showFieldValue(historyLimitEl, limitSaved, (draft) => draft.trim() === limitSaved)) {
      clearHistoryError();
    }
    syncSwitch(historyEnabledEl, history.enabled);
  };

  const renderPin = (pin: PinSettings): void => {
    pinSettings = pin;
    syncSwitch(pinRestoreEl, pin.restore);
  };

  const renderUpdate = (update: UpdateSettings): void => {
    updateSettings = update ?? { checkOnStartup: true };
    syncSwitch(updateStartupEl, updateSettings.checkOnStartup);
    renderUpdateStatus();
  };

  // 手动检查结果内联展示:检查中显示过渡文案,完成后按结果切换;
  // 「下载并安装」只在发现新版本时出现,点击走与托盘相同的确认安装。
  const renderUpdateStatus = (): void => {
    if (!updateCheckResult) {
      updateStatusEl.hidden = true;
      updateStatusEl.textContent = "";
      updateOpenEl.hidden = true;
      return;
    }
    updateStatusEl.hidden = false;
    if (updateCheckResult.kind === "available") {
      updateStatusEl.textContent = t("updates.available", { version: updateCheckResult.version });
      updateOpenEl.hidden = false;
    } else if (updateCheckResult.kind === "uptodate") {
      updateStatusEl.textContent = t("updates.uptodate", { version: updateCheckResult.version });
      updateOpenEl.hidden = true;
    } else {
      updateStatusEl.textContent = t("updates.check_failed", { error: updateCheckResult.detail });
      updateOpenEl.hidden = true;
    }
  };

  // R3:录制格式按钮每次重建(与美化预设一致),方向键漫游后还原焦点。
  const renderRecording = (settings: RecordingSettings): void => {
    recordingSettings = settings;
    syncSwitch(recordingEnabledEl, settings.enabled);
    const activeFormat =
      document.activeElement instanceof HTMLButtonElement &&
      recordingFormatsEl.contains(document.activeElement)
        ? (document.activeElement.dataset.recordingFormat ?? null)
        : null;
    recordingFormatsEl.replaceChildren();
    if (settings.enabled) {
      delete recordingFormatsEl.dataset.tooltip;
    } else {
      recordingFormatsEl.dataset.tooltip = t("settings.recording.disabled_reason");
    }
    for (const item of RECORDING_FORMATS) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "choice";
      button.dataset.recordingFormat = item.value;
      button.setAttribute("role", "radio");
      button.textContent = t(item.labelKey);
      const selected = item.value === settings.format;
      button.setAttribute("aria-checked", selected ? "true" : "false");
      button.classList.toggle("selected", selected);
      // 开关关闭时格式仍可见；disabled 后点击与方向键都不改写格式。
      button.disabled = !settings.enabled;
      // 漫游 tabindex:与语言/预设组一致的 radio 组键盘行为。
      button.tabIndex = selected ? 0 : -1;
      recordingFormatsEl.append(button);
    }
    if (activeFormat) {
      recordingFormatsEl
        .querySelector<HTMLButtonElement>(`[data-recording-format="${activeFormat}"]`)
        ?.focus();
    }
    const activeFps =
      document.activeElement instanceof HTMLButtonElement &&
      recordingFpsEl.contains(document.activeElement)
        ? (document.activeElement.dataset.recordingFps ?? null)
        : null;
    recordingFpsEl.replaceChildren();
    if (settings.enabled) {
      delete recordingFpsEl.dataset.tooltip;
    } else {
      recordingFpsEl.dataset.tooltip = t("settings.recording.disabled_reason");
    }
    for (const fps of RECORDING_FPS) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "choice";
      button.dataset.recordingFps = String(fps);
      button.setAttribute("role", "radio");
      button.textContent = t("settings.recording.fps_option", { fps: String(fps) });
      const effective =
        settings.fps === 10 || settings.fps === 15 || settings.fps === 30
          ? settings.fps
          : settings.format === "mp4"
            ? 30
            : 15;
      const selected = fps === effective;
      button.setAttribute("aria-checked", selected ? "true" : "false");
      button.classList.toggle("selected", selected);
      button.disabled = !settings.enabled;
      button.tabIndex = selected ? 0 : -1;
      recordingFpsEl.append(button);
    }
    if (activeFps) {
      recordingFpsEl
        .querySelector<HTMLButtonElement>(`[data-recording-fps="${activeFps}"]`)
        ?.focus();
    }
    recordingUnavailableEl.hidden = settings.enabled;
  };

  const renderLanguage = (language: string): void => {
    languageRoot.querySelectorAll<HTMLButtonElement>("[data-language-value]").forEach((button) => {
      const selected = button.dataset.languageValue === language;
      button.setAttribute("aria-checked", selected ? "true" : "false");
      button.classList.toggle("selected", selected);
      // 漫游 tabindex:整组一个 Tab 停靠点,方向键在组内移动并选中。
      button.tabIndex = selected ? 0 : -1;
    });
  };

  const renderTheme = (theme: ThemeSetting): void => {
    themeRoot.querySelectorAll<HTMLButtonElement>("[data-theme-value]").forEach((button) => {
      const selected = button.dataset.themeValue === theme;
      button.setAttribute("aria-checked", selected ? "true" : "false");
      button.classList.toggle("selected", selected);
      button.tabIndex = selected ? 0 : -1;
    });
  };
  const renderAccent = (accent: AccentSetting): void => {
    accentRoot.querySelectorAll<HTMLButtonElement>("[data-accent-value]").forEach((button) => {
      const selected = button.dataset.accentValue === accent;
      button.setAttribute("aria-checked", selected ? "true" : "false");
      button.classList.toggle("selected", selected);
      button.tabIndex = selected ? 0 : -1;
    });
  };
  renderTheme(getTheme());
  renderAccent(getAccent());
  onThemeChanged(() => {
    renderTheme(getTheme());
    renderAccent(getAccent());
  });

  const render = (settings: UiSettings): void => {
    lastSettings = settings;
    if (settings.notice) {
      noticeEl.hidden = false;
      noticeEl.textContent = settings.notice;
    } else {
      noticeEl.hidden = true;
      noticeEl.textContent = "";
    }

    const tray = settings.tray;
    if (tray && !tray.available) {
      trayNoticeEl.hidden = false;
      trayNoticeEl.textContent =
        tray.message ?? t("settings.tray.unavailable_fallback");
    } else {
      trayNoticeEl.hidden = true;
      trayNoticeEl.textContent = "";
    }

    renderLanguage(settings.language);

    // 热键行整表重建:照 renderRegionTools 的做法先记下聚焦的槽位,重建后
    // 还原焦点,否则点击录制/清除、Esc 取消后的重渲染会把键盘 Tab 序打回
    // 起点;焦点已在热键区外时不强行抢回。清除按钮没有 data-mode,用同行的
    // data-hotkey-clear 槽位兜底,清除后按钮消失也能落回该行热键按钮。
    const activeHotkeyElement = document.activeElement;
    const activeHotkey =
      activeHotkeyElement instanceof HTMLButtonElement && hotkeyRoot.contains(activeHotkeyElement)
        ? (activeHotkeyElement.dataset.mode ?? activeHotkeyElement.dataset.hotkeyClear ?? null)
        : null;
    hotkeyRoot.replaceChildren();
    for (const slot of HOTKEY_SLOTS) {
      const slotLabel = t(HOTKEY_LABEL_KEY[slot]);
      const optional = slot === "clipboardpin";
      const accelerator = hotkeyValue(settings.hotkeys, slot);
      const display = accelerator
        ? spokenAccelerator(accelerator)
        : t("settings.hotkeys.unbound");
      const row = document.createElement("div");
      row.className = "hotkey-row";
      const errorText = hotkeyErrorText(hotkeyError(settings.hotkeyErrors, slot));
      if (errorText) {
        row.classList.add("has-error");
      }

      const label = document.createElement("div");
      label.className = "label";
      label.textContent = slotLabel;

      const button = document.createElement("button");
      button.type = "button";
      button.className = "hotkey-btn";
      button.dataset.mode = slot;
      button.dataset.tooltip = t(
        recording === slot ? "settings.hotkey.recording_title" : "settings.hotkey.title",
      );
      button.setAttribute(
        "aria-label",
        recording === slot
          ? t("settings.hotkey.aria_recording", { mode: slotLabel })
          : accelerator
            ? t("settings.hotkey.aria_current", {
                mode: slotLabel,
                accelerator: display,
              })
            : t("settings.hotkey.aria_unbound", { mode: slotLabel }),
      );
      if (recording === slot || !accelerator) {
        button.textContent = recording === slot ? recordingButtonLabel() : display;
      } else {
        // 已绑定的组合拆成一枚枚键帽;读屏名称仍由上面的 aria-label 给出。
        appendKeycaps(button, accelerator);
      }
      if (recording === slot) {
        button.classList.add("recording");
      } else if (!accelerator) {
        button.classList.add("is-unbound");
      }

      const error = document.createElement("p");
      error.className = "error";
      error.id = `hotkey-error-${slot}`;
      error.setAttribute("role", "alert");
      error.textContent = errorText;
      error.hidden = !errorText;
      if (errorText) {
        button.setAttribute("aria-describedby", error.id);
      }

      row.append(label);
      // 可选绑定的行在热键按钮旁提供清除按钮;CSSOM 写样式不受未来 CSP 的
      // style-src 限制,同时保持既有两列网格不变。
      const controls = document.createElement("div");
      controls.style.display = "flex";
      controls.style.alignItems = "center";
      controls.style.gap = "6px";
      controls.style.gridArea = "btn";
      controls.append(button);
      // 可选绑定始终留出清除按钮的位置。未绑定时只占位、不能点，
      // 录制中拿掉，避免误触把正在录的键清掉。
      if (optional && recording !== slot) {
        const clear = document.createElement("button");
        clear.type = "button";
        clear.className = "choice hotkey-clear";
        clear.dataset.hotkeyClear = slot;
        clear.dataset.tooltip = t("settings.hotkeys.clear_title");
        clear.textContent = t("settings.hotkeys.clear");
        if (!accelerator) {
          clear.dataset.reserved = "true";
          clear.tabIndex = -1;
          clear.setAttribute("aria-hidden", "true");
        }
        controls.append(clear);
      }
      row.append(controls, error);
      hotkeyRoot.append(row);
    }
    if (activeHotkey) {
      hotkeyRoot.querySelector<HTMLButtonElement>(`[data-mode="${activeHotkey}"]`)?.focus();
    }
    applySearch();

    switchEl.setAttribute("aria-checked", settings.autostart.enabled ? "true" : "false");
    switchEl.classList.toggle("on", settings.autostart.enabled);
    helpEl.textContent = autostartHelp(
      settings.autostart.enabled,
      settings.autostart.message,
    );
    helpEl.classList.toggle("error-text", Boolean(settings.autostart.message));

    renderCapture(settings.capture);
    renderRegionTools(settings.regionTools);
    renderHistory(settings.history);
    renderExport(settings);
    renderPin(settings.pin);
    renderUpdate(settings.update);
    renderRecording(settings.recording ?? { ...DEFAULT_RECORDING });
    reserveQuitWidth();
  };

  const showExportError = (message: string): void => {
    const wasHidden = exportErrorEl.hidden;
    exportErrorEl.hidden = false;
    exportErrorEl.textContent = message;
    const field = document.activeElement;
    if (wasHidden && (field === paddingEl || field === radiusEl)) {
      exportErrorEl.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
  };

  const beautifyNumberInvalid = (input: HTMLInputElement, max: number): boolean => {
    if (!exportAppearance.applyBeautify || input.disabled) {
      return false;
    }
    const raw = input.value.trim();
    if (!/^\d+$/.test(raw)) {
      return true;
    }
    const value = Number(raw);
    return !Number.isSafeInteger(value) || value < 0 || value > max;
  };

  // 内边距和圆角共用一条错误。改对其中一个时，另一个仍不合法就继续标红，并换成它的说明。
  const syncBeautifyErrors = (): void => {
    const paddingBad = beautifyNumberInvalid(paddingEl, 240);
    const radiusBad = beautifyNumberInvalid(radiusEl, 160);
    paddingEl.toggleAttribute("aria-invalid", paddingBad);
    radiusEl.toggleAttribute("aria-invalid", radiusBad);
    if (paddingBad) {
      showExportError(t("settings.export.padding_error"));
    } else if (radiusBad) {
      showExportError(t("settings.export.radius_error"));
    } else {
      exportErrorEl.hidden = true;
      exportErrorEl.textContent = "";
    }
  };

  const renderExport = (settings: UiSettings): void => {
    const stored = settings.export?.beautify ?? DEFAULT_BEAUTIFY;
    const preset = BEAUTIFY_PRESETS.some((item) => item.id === stored.preset)
      ? stored.preset
      : DEFAULT_BEAUTIFY.preset;
    exportAppearance = {
      beautify: {
        preset,
        padding: clampInt(stored.padding, 0, 240, DEFAULT_BEAUTIFY.padding),
        radius: clampInt(stored.radius, 0, 160, DEFAULT_BEAUTIFY.radius),
        shadow: stored.shadow !== false,
      },
      filenameTemplate: settings.export?.filenameTemplate ?? "",
      applyBeautify: settings.export?.applyBeautify === true,
      useFilenameTemplate: settings.export?.useFilenameTemplate === true,
    };
    syncSwitch(applyBeautifyEl, exportAppearance.applyBeautify);
    syncSwitch(useFilenameTemplateEl, exportAppearance.useFilenameTemplate);
    const templateSaved = exportAppearance.filenameTemplate;
    showFieldValue(templateEl, templateSaved, (draft) => draft === templateSaved);
    templateEl.disabled = !exportAppearance.useFilenameTemplate;
    templateTokensEl.querySelectorAll<HTMLButtonElement>("[data-insert-token]").forEach((button) => {
      button.disabled = !exportAppearance.useFilenameTemplate;
    });
    // 能编辑时提示只重复「文件名模板」，还会盖住下面的美化标题。原因只在禁用时出现。
    if (exportAppearance.useFilenameTemplate) {
      templateEl.parentElement?.removeAttribute("data-tooltip");
    } else {
      templateEl.parentElement?.setAttribute(
        "data-tooltip",
        t("settings.export.template_disabled"),
      );
    }
    syncTemplateLimit();
    const paddingSaved = String(exportAppearance.beautify.padding);
    showFieldValue(paddingEl, paddingSaved, (draft) => draft.trim() === paddingSaved);
    const radiusSaved = String(exportAppearance.beautify.radius);
    showFieldValue(radiusEl, radiusSaved, (draft) => draft.trim() === radiusSaved);
    paddingEl.disabled = !exportAppearance.applyBeautify;
    radiusEl.disabled = !exportAppearance.applyBeautify;
    paddingRangeEl.disabled = !exportAppearance.applyBeautify;
    radiusRangeEl.disabled = !exportAppearance.applyBeautify;
    syncRangeControl(paddingRangeEl, clampInt(Number(paddingEl.value), 0, 240, exportAppearance.beautify.padding), 240);
    syncRangeControl(radiusRangeEl, clampInt(Number(radiusEl.value), 0, 160, exportAppearance.beautify.radius), 160);
    shadowEl.disabled = !exportAppearance.applyBeautify;
    // 禁用的开关收不到悬停，原因挂在整行上，点标题或灰开关都能看到。
    delete shadowEl.dataset.tooltip;
    const shadowRow = shadowEl.closest(".setting-row");
    if (shadowRow instanceof HTMLElement) {
      if (exportAppearance.applyBeautify) {
        shadowRow.removeAttribute("data-tooltip");
      } else {
        shadowRow.setAttribute("data-tooltip", t("settings.export.beautify_disabled"));
      }
    }
    const beautifyReason = exportAppearance.applyBeautify
      ? null
      : t("settings.export.beautify_disabled");
    for (const element of [paddingEl, radiusEl]) {
      if (beautifyReason) {
        element.parentElement?.setAttribute("data-tooltip", beautifyReason);
      } else {
        element.parentElement?.removeAttribute("data-tooltip");
      }
    }
    syncBeautifyErrors();
    syncSwitch(shadowEl, exportAppearance.beautify.shadow);
    // 预设按钮每次重建:方向键漫游后焦点落在被替换节点上,这里记住并还原。
    const activePreset =
      document.activeElement instanceof HTMLButtonElement &&
      presetRoot.contains(document.activeElement)
        ? (document.activeElement.dataset.beautifyPreset ?? null)
        : null;
    presetRoot.replaceChildren();
    if (exportAppearance.applyBeautify) {
      delete presetRoot.dataset.tooltip;
    } else {
      presetRoot.dataset.tooltip = t("settings.export.beautify_disabled");
    }
    for (const item of BEAUTIFY_PRESETS) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "choice";
      button.dataset.beautifyPreset = item.id;
      button.setAttribute("role", "radio");
      button.textContent = t(item.labelKey);
      button.disabled = !exportAppearance.applyBeautify;
      const selected = item.id === exportAppearance.beautify.preset;
      button.setAttribute("aria-checked", selected ? "true" : "false");
      button.classList.toggle("selected", selected);
      // 漫游 tabindex:与语言组一致的 radio 组键盘行为。
      button.tabIndex = selected ? 0 : -1;
      const chip = document.createElement("span");
      chip.className = "preset-swatch";
      chip.setAttribute("aria-hidden", "true");
      chip.style.background = item.swatch;
      button.prepend(chip);
      presetRoot.append(button);
    }
    if (activePreset) {
      presetRoot
        .querySelector<HTMLButtonElement>(`[data-beautify-preset="${activePreset}"]`)
        ?.focus();
    }
    syncBeautifySample();
  };

  const syncRangeControl = (range: HTMLInputElement, value: number, max: number): void => {
    const clamped = clampInt(value, 0, max, 0);
    range.value = String(clamped);
    const pct = max > 0 ? Math.round((clamped / max) * 1000) / 10 : 0;
    range.style.setProperty("--range-pct", `${pct}%`);
  };

  // 样张跟随当前背景、留白、圆角与阴影;拖动滑块或键入数字时可传入草稿实时预览。
  const syncBeautifySample = (override?: { padding?: number; radius?: number }): void => {
    const sample = root.querySelector<HTMLElement>("[data-beautify-sample]");
    if (!sample) {
      return;
    }
    const { beautify, applyBeautify } = exportAppearance;
    const preset = BEAUTIFY_PRESETS.find((item) => item.id === beautify.preset) ?? BEAUTIFY_PRESETS[0];
    const padding = override?.padding ?? beautify.padding;
    const radius = override?.radius ?? beautify.radius;
    const scaled = (value: number): string =>
      `${Math.min(SAMPLE_MAX, Math.round(value * SAMPLE_SCALE))}px`;
    sample.classList.toggle("is-off", !applyBeautify);
    sample.style.setProperty("--sample-bg", preset.swatch);
    sample.style.setProperty("--sample-padding", scaled(padding));
    sample.style.setProperty("--sample-radius", scaled(radius));
    sample.style.setProperty(
      "--sample-shadow",
      beautify.shadow ? "0 10px 22px -8px rgba(15, 23, 42, 0.55)" : "none",
    );
  };

  const applyAppearance = async (
    next: ExportAppearance,
    source?: HTMLButtonElement | null,
  ): Promise<void> => {
    setApplying(true, source);
    try {
      const settings = await invoke<UiSettings>("set_export_appearance", { appearance: next });
      render(settings);
      notifySaved();
    } catch (error) {
      showInvokeError(error);
    } finally {
      setApplying(false, source);
    }
  };

  // invoke 失败给本地化提示,后接后端细节(ADR-5);不直出英文原文。
  // 与后端下发的 settings.notice 分属不同元素:render() 重绘不再覆盖错误,
  // 错误也不会掩盖后端通知。
  const showInvokeError = (error: unknown): void => {
    const detail = error instanceof Error ? error.message : String(error);
    invokeNoticeEl.hidden = false;
    invokeNoticeEl.textContent = t("settings.error.invoke_failed", { detail });
  };

  // R3:设置写回成功的短暂反馈行;role=status、非模态、不抢焦点,
  // 按共享时长自动隐藏。只在用户发起的 apply 成功路径置位,
  // 后台静默刷新(refresh)与失败路径(showInvokeError)均不触发。
  let savedNoticeTimer = 0;
  const notifySaved = (): void => {
    // 成功写回取代陈旧的 invoke 失败横幅:错误常驻到下一次操作覆盖,
    // 本次成功保存即覆盖点,不再让用户误以为设置一直没写入。
    invokeNoticeEl.hidden = true;
    invokeNoticeEl.textContent = "";
    savedNoticeEl.textContent = t("settings.saved");
    savedNoticeEl.hidden = false;
    const covered = document.activeElement;
    if (covered instanceof HTMLElement && panelsRoot.contains(covered)) {
      const toastTop = savedNoticeEl.getBoundingClientRect().top;
      // 提示浮在滚动区上。控件已经在视口里时，scrollIntoView 不会再挪，刚改的开关会一直被「已保存」挡住。
      const overlap = covered.getBoundingClientRect().bottom - (toastTop - 8);
      if (overlap > 0) {
        panelsRoot.scrollTop += overlap;
      }
    }
    window.clearTimeout(savedNoticeTimer);
    savedNoticeTimer = window.setTimeout(() => {
      savedNoticeEl.hidden = true;
      savedNoticeEl.textContent = "";
    }, NOTICE_AUTO_HIDE_MS);
  };

  const refresh = async (): Promise<void> => {
    try {
      const settings = await invoke<UiSettings>("get_ui_settings");
      render(settings);
    } catch (error) {
      showInvokeError(error);
    }
  };

  const applyHotkey = async (slot: HotkeySlot, accelerator: string): Promise<void> => {
    setApplying(true);
    try {
      // R8:剪贴板贴图热键走独立字段与命令,空串表示清除绑定。
      const settings =
        slot === "clipboardpin"
          ? await invoke<UiSettings>("set_pin_clipboard_hotkey", { accelerator })
          : await invoke<UiSettings>("set_hotkey", { mode: slot, accelerator });
      recording = null;
      heldModifiers = [];
      render(settings);
      notifySaved();
    } catch (error) {
      showInvokeError(error);
    } finally {
      setApplying(false);
    }
  };

  const applyRegionTools = async (next: RegionTools): Promise<void> => {
    setApplying(true);
    try {
      const settings = await invoke<UiSettings>("set_region_tools", { tools: next });
      render(settings);
      notifySaved();
    } catch (error) {
      showInvokeError(error);
    } finally {
      setApplying(false);
    }
  };

  const applyCapture = async (
    next: CaptureSettings,
    source?: HTMLButtonElement | null,
  ): Promise<void> => {
    setApplying(true, source);
    try {
      const settings = await invoke<UiSettings>("set_capture_settings", {
        settings: next,
      });
      render(settings);
      notifySaved();
    } catch (error) {
      showInvokeError(error);
    } finally {
      setApplying(false, source);
    }
  };

  const applyHistory = async (
    next: HistorySettings,
    source?: HTMLButtonElement | null,
  ): Promise<void> => {
    setApplying(true, source);
    try {
      const settings = await invoke<UiSettings>("set_history_settings", {
        settings: next,
      });
      render(settings);
      notifySaved();
    } catch (error) {
      showInvokeError(error);
    } finally {
      setApplying(false, source);
    }
  };

  const applyPin = async (
    next: PinSettings,
    source?: HTMLButtonElement | null,
  ): Promise<void> => {
    setApplying(true, source);
    try {
      const settings = await invoke<UiSettings>("set_pin_settings", { settings: next });
      render(settings);
      notifySaved();
    } catch (error) {
      showInvokeError(error);
    } finally {
      setApplying(false, source);
    }
  };

  const applyUpdateSettings = async (
    next: UpdateSettings,
    source?: HTMLButtonElement | null,
  ): Promise<void> => {
    setApplying(true, source);
    try {
      const settings = await invoke<UiSettings>("set_update_settings", { settings: next });
      render(settings);
      notifySaved();
    } catch (error) {
      showInvokeError(error);
    } finally {
      setApplying(false, source);
    }
  };

  // R3:录屏开关与录制格式;托盘入口按新值立即重建,选区入口打开时读取。
  const applyRecording = async (
    next: RecordingSettings,
    source?: HTMLButtonElement | null,
  ): Promise<void> => {
    setApplying(true, source);
    try {
      const settings = await invoke<UiSettings>("set_recording_settings", { settings: next });
      render(settings);
      notifySaved();
    } catch (error) {
      showInvokeError(error);
    } finally {
      setApplying(false, source);
    }
  };

  const applyLanguageSetting = async (language: LanguageSetting): Promise<void> => {
    setApplying(true);
    try {
      const settings = await invoke<UiSettings>("set_language", { language });
      render(settings);
      notifySaved();
    } catch (error) {
      showInvokeError(error);
    } finally {
      setApplying(false);
    }
  };

  const commitDelay = (): void => {
    const raw = delayEl.value.trim();
    if (!/^\d+$/.test(raw)) {
      showDelayError(t("settings.capture.delay_error"));
      return;
    }
    const seconds = Number(raw);
    if (!Number.isSafeInteger(seconds) || seconds < 0 || seconds > 60) {
      showDelayError(t("settings.capture.delay_error"));
      return;
    }
    clearDelayError();
    if (seconds === captureSettings.delaySeconds) {
      return;
    }
    void applyCapture({ ...captureSettings, delaySeconds: seconds });
  };

  delayEl.addEventListener("input", () => {
    rememberFieldDraft(delayEl);
  });
  delayEl.addEventListener("change", () => {
    commitFieldWhenIdle(delayEl, commitDelay);
  });
  delayEl.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      delayEl.blur();
    }
  });

  captureCursorEl.addEventListener("click", () => {
    if (applying) {
      replayClick(captureCursorEl);
      return;
    }
    const next = captureCursorEl.getAttribute("aria-checked") !== "true";
    void applyCapture({ ...captureSettings, captureCursor: next }, captureCursorEl);
  });

  multiMonitorEl.addEventListener("click", () => {
    if (applying) {
      replayClick(multiMonitorEl);
      return;
    }
    const next = multiMonitorEl.getAttribute("aria-checked") !== "true";
    void applyCapture({ ...captureSettings, multiMonitor: next }, multiMonitorEl);
  });

  longCaptureEl.addEventListener("click", () => {
    if (applying) {
      replayClick(longCaptureEl);
      return;
    }
    const next = longCaptureEl.getAttribute("aria-checked") !== "true";
    void applyCapture({ ...captureSettings, longCapture: next }, longCaptureEl);
  });

  regionToolsEl.addEventListener("click", (event) => {
    if (applying) {
      const button = event.target instanceof Element ? event.target.closest("button") : null;
      if (button instanceof HTMLButtonElement) {
        replayClick(button);
      }
      return;
    }
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    const button = target.closest("[data-region-tool]");
    if (!(button instanceof HTMLButtonElement)) {
      return;
    }
    const id = button.dataset.regionTool as keyof RegionTools | undefined;
    if (!id || !(id in regionTools)) {
      return;
    }
    void applyRegionTools({ ...regionTools, [id]: !regionTools[id] });
  });

  resetRegionToolsEl.addEventListener("click", () => {
    if (applying) {
      replayClick(resetRegionToolsEl);
      return;
    }
    void applyRegionTools({ ...DEFAULT_REGION_TOOLS });
  });

  const commitHistoryLimit = (): void => {
    const raw = historyLimitEl.value.trim();
    if (!/^\d+$/.test(raw)) {
      showHistoryError(t("settings.history.limit_error"));
      return;
    }
    const limit = Number(raw);
    if (!Number.isSafeInteger(limit) || limit < 5 || limit > 200) {
      showHistoryError(t("settings.history.limit_error"));
      return;
    }
    clearHistoryError();
    if (limit === historySettings.limit) {
      return;
    }
    void applyHistory({ ...historySettings, limit });
  };

  historyLimitEl.addEventListener("input", () => {
    rememberFieldDraft(historyLimitEl);
  });
  historyLimitEl.addEventListener("change", () => {
    commitFieldWhenIdle(historyLimitEl, commitHistoryLimit);
  });
  historyLimitEl.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      historyLimitEl.blur();
    }
  });

  historyEnabledEl.addEventListener("click", () => {
    if (applying) {
      replayClick(historyEnabledEl);
      return;
    }
    const next = historyEnabledEl.getAttribute("aria-checked") !== "true";
    void applyHistory({ ...historySettings, enabled: next }, historyEnabledEl);
  });

  historyOpenEl.addEventListener("click", () => {
    void invoke("open_history").catch(showInvokeError);
  });

  openGuideEl.addEventListener("click", () => {
    void invoke("open_guide").catch(showInvokeError);
  });

  pinRestoreEl.addEventListener("click", () => {
    if (applying) {
      replayClick(pinRestoreEl);
      return;
    }
    const next = pinRestoreEl.getAttribute("aria-checked") !== "true";
    void applyPin({ ...pinSettings, restore: next }, pinRestoreEl);
  });

  updateStartupEl.addEventListener("click", () => {
    if (applying) {
      replayClick(updateStartupEl);
      return;
    }
    const next = updateStartupEl.getAttribute("aria-checked") !== "true";
    void applyUpdateSettings({ ...updateSettings, checkOnStartup: next }, updateStartupEl);
  });

  // 手动检查是只读操作,不进 applying 写回互斥;用 aria-busy 防重入即可。
  updateCheckEl.addEventListener("click", () => {
    if (updateCheckEl.getAttribute("aria-busy") === "true") {
      return;
    }
    updateCheckEl.setAttribute("aria-busy", "true");
    updateCheckResult = null;
    updateStatusEl.hidden = false;
    updateStatusEl.textContent = t("settings.update.checking");
    updateOpenEl.hidden = true;
    void invoke<UpdateStatusPayload>("check_for_updates")
      .then((status) => {
        updateCheckResult =
          status.status === "available"
            ? { kind: "available", version: status.latest }
            : { kind: "uptodate", version: status.current };
      })
      .catch((error: unknown) => {
        const detail = error instanceof Error ? error.message : String(error);
        updateCheckResult = { kind: "failed", detail };
      })
      .finally(() => {
        updateCheckEl.removeAttribute("aria-busy");
        renderUpdateStatus();
      });
  });

  updateOpenEl.addEventListener("click", () => {
    void invoke("confirm_available_update").catch(showInvokeError);
  });

  recordingEnabledEl.addEventListener("click", () => {
    if (applying) {
      replayClick(recordingEnabledEl);
      return;
    }
    const next = recordingEnabledEl.getAttribute("aria-checked") !== "true";
    void applyRecording({ ...recordingSettings, enabled: next }, recordingEnabledEl);
  });

  recordingFormatsEl.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element) || !recordingSettings.enabled) {
      return;
    }
    if (applying) {
      const pending = target.closest("button");
      if (pending instanceof HTMLButtonElement) {
        replayClick(pending);
      }
      return;
    }
    const button = target.closest("[data-recording-format]");
    if (!(button instanceof HTMLButtonElement) || button.disabled) {
      return;
    }
    const format = button.dataset.recordingFormat as RecordingFormat | undefined;
    if (!format || format === recordingSettings.format) {
      return;
    }
    void applyRecording({ ...recordingSettings, format });
  });

  recordingFpsEl.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element) || !recordingSettings.enabled) {
      return;
    }
    if (applying) {
      const pending = target.closest("button");
      if (pending instanceof HTMLButtonElement) {
        replayClick(pending);
      }
      return;
    }
    const button = target.closest("[data-recording-fps]");
    if (!(button instanceof HTMLButtonElement) || button.disabled) {
      return;
    }
    const fps = Number(button.dataset.recordingFps);
    if (fps !== 10 && fps !== 15 && fps !== 30) {
      return;
    }
    if (fps === recordingSettings.fps) {
      return;
    }
    void applyRecording({ ...recordingSettings, fps });
  });

  let logDirectory = "";
  logPathEl.style.overflowWrap = "anywhere";
  logPathEl.style.userSelect = "text";
  const renderLogPath = (): void => {
    logPathEl.textContent = logDirectory.trim() ? logDirectory : t("settings.logs.unavailable");
  };
  const loadLogDirectory = (): void => {
    void invoke<string>("log_directory")
      .then((path) => {
        logDirectory = path;
        renderLogPath();
      })
      .catch(() => {
        logDirectory = "";
        renderLogPath();
      });
  };
  loadLogDirectory();
  openLogsEl.addEventListener("click", () => {
    void invoke("open_log_directory").catch(() => {
      invokeNoticeEl.hidden = false;
      invokeNoticeEl.textContent = t("settings.logs.open_failed");
    });
  });

  applyBeautifyEl.addEventListener("click", () => {
    if (applying) {
      replayClick(applyBeautifyEl);
      return;
    }
    const next = applyBeautifyEl.getAttribute("aria-checked") !== "true";
    void applyAppearance({ ...exportAppearance, applyBeautify: next }, applyBeautifyEl);
  });

  useFilenameTemplateEl.addEventListener("click", () => {
    if (applying) {
      replayClick(useFilenameTemplateEl);
      return;
    }
    const next = useFilenameTemplateEl.getAttribute("aria-checked") !== "true";
    void applyAppearance({ ...exportAppearance, useFilenameTemplate: next }, useFilenameTemplateEl);
  });

  const commitTemplate = (): void => {
    if (!exportAppearance.useFilenameTemplate) {
      return;
    }
    const next = templateEl.value;
    if (next === exportAppearance.filenameTemplate) {
      return;
    }
    void applyAppearance({ ...exportAppearance, filenameTemplate: next });
  };

  const syncTemplateLimit = (): void => {
    const active = !templateEl.disabled;
    const full = active && templateEl.value.length >= templateEl.maxLength;
    const unsafe = active && /[<>:"/\\|?*]/.test(templateEl.value);
    // 保存时会去掉文件名首尾的空格和句点。和非法字符一样，输入时就要能看见，而不是存完才发现名字变了。
    const trimmed = active && /^(?:[ .]+)|(?:[ .]+)$/.test(templateEl.value);
    // CON、AUX 等保留名会在末尾被加上 _。序号占位符落在第一个句点前时，结果取决于序号，不在这里猜。
    const reserved = active && reservedFilenameStem(templateEl.value);
    templateEl.classList.toggle("is-full", full);
    templateEl.classList.toggle("is-unsafe", unsafe);
    templateEl.classList.toggle("is-trimmed", trimmed);
    templateEl.classList.toggle("is-reserved", reserved);
    templatePreviewEl.classList.toggle("is-muted", !active);
    templatePreviewEl.textContent = t("settings.export.template_preview", {
      example: previewFilename(active ? templateEl.value : ""),
    });
    const templateNotice = unsafe
      ? t("settings.export.template_unsafe")
      : reserved
        ? t("settings.export.template_reserved")
        : trimmed
          ? t("settings.export.template_trim")
          : full
            ? t("settings.export.template_limit", { max: templateEl.maxLength })
            : "";
    // 红框旁边直接写出原因。只靠悬停标题时，光标还在框里就看不到保存后会变成什么样。
    if (templateNotice) {
      const wasHidden = templateNoticeEl.hidden;
      templateEl.title = templateNotice;
      templateNoticeEl.hidden = false;
      templateNoticeEl.textContent = templateNotice;
      templateEl.setAttribute("aria-describedby", "template-notice");
      revealWhileEditing(templateNoticeEl, wasHidden, templateEl);
    } else {
      templateEl.removeAttribute("title");
      templateNoticeEl.hidden = true;
      templateNoticeEl.textContent = "";
      templateEl.removeAttribute("aria-describedby");
    }
  };

  templateTokensEl.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element) || templateEl.disabled) {
      return;
    }
    const button = target.closest("[data-insert-token]");
    if (!(button instanceof HTMLButtonElement) || button.disabled) {
      return;
    }
    const token = button.dataset.insertToken;
    if (!token) {
      return;
    }
    const start = templateEl.selectionStart ?? templateEl.value.length;
    const end = templateEl.selectionEnd ?? start;
    const before = templateEl.value.slice(0, start);
    const after = templateEl.value.slice(end);
    const combined = `${before}${token}${after}`.slice(0, templateEl.maxLength);
    templateEl.value = combined;
    const caret = Math.min(start + token.length, combined.length);
    templateEl.focus();
    templateEl.setSelectionRange(caret, caret);
    rememberFieldDraft(templateEl);
    syncTemplateLimit();
    commitFieldWhenIdle(templateEl, commitTemplate);
  });

  templateEl.addEventListener("beforeinput", (event) => {
    if (templateEl.disabled || templateEl.value.length < templateEl.maxLength) {
      return;
    }
    if (!event.inputType.startsWith("insert")) {
      return;
    }
    syncTemplateLimit();
  });
  templateEl.addEventListener("input", () => {
    rememberFieldDraft(templateEl);
    syncTemplateLimit();
  });
  templateEl.addEventListener("change", () => {
    commitFieldWhenIdle(templateEl, commitTemplate);
  });

  const commitBeautifyNumber = (
    input: HTMLInputElement,
    field: "padding" | "radius",
    max: number,
  ): void => {
    if (!exportAppearance.applyBeautify) {
      return;
    }
    const raw = input.value.trim();
    if (!/^\d+$/.test(raw)) {
      syncBeautifyErrors();
      return;
    }
    const value = Number(raw);
    if (!Number.isSafeInteger(value) || value < 0 || value > max) {
      syncBeautifyErrors();
      return;
    }
    syncBeautifyErrors();
    if (value === exportAppearance.beautify[field]) {
      return;
    }
    void applyAppearance({
      ...exportAppearance,
      beautify: { ...exportAppearance.beautify, [field]: value },
    });
  };

  const previewLiveBeautify = (): void => {
    const pad = Number(paddingEl.value.trim());
    const rad = Number(radiusEl.value.trim());
    const validPad = /^\d+$/.test(paddingEl.value.trim()) && pad >= 0 && pad <= 240;
    const validRad = /^\d+$/.test(radiusEl.value.trim()) && rad >= 0 && rad <= 160;
    if (validPad) {
      syncRangeControl(paddingRangeEl, pad, 240);
    }
    if (validRad) {
      syncRangeControl(radiusRangeEl, rad, 160);
    }
    syncBeautifySample({
      padding: validPad ? pad : exportAppearance.beautify.padding,
      radius: validRad ? rad : exportAppearance.beautify.radius,
    });
  };

  paddingRangeEl.addEventListener("input", () => {
    const value = clampInt(Number(paddingRangeEl.value), 0, 240, 0);
    paddingEl.value = String(value);
    rememberFieldDraft(paddingEl);
    syncRangeControl(paddingRangeEl, value, 240);
    syncBeautifySample({
      padding: value,
      radius: clampInt(Number(radiusEl.value), 0, 160, exportAppearance.beautify.radius),
    });
  });
  paddingRangeEl.addEventListener("change", () => {
    commitFieldWhenIdle(paddingEl, () => commitBeautifyNumber(paddingEl, "padding", 240));
  });
  radiusRangeEl.addEventListener("input", () => {
    const value = clampInt(Number(radiusRangeEl.value), 0, 160, 0);
    radiusEl.value = String(value);
    rememberFieldDraft(radiusEl);
    syncRangeControl(radiusRangeEl, value, 160);
    syncBeautifySample({
      padding: clampInt(Number(paddingEl.value), 0, 240, exportAppearance.beautify.padding),
      radius: value,
    });
  });
  radiusRangeEl.addEventListener("change", () => {
    commitFieldWhenIdle(radiusEl, () => commitBeautifyNumber(radiusEl, "radius", 160));
  });

  paddingEl.addEventListener("input", () => {
    rememberFieldDraft(paddingEl);
    previewLiveBeautify();
  });
  paddingEl.addEventListener("change", () => {
    commitFieldWhenIdle(paddingEl, () => commitBeautifyNumber(paddingEl, "padding", 240));
  });
  radiusEl.addEventListener("input", () => {
    rememberFieldDraft(radiusEl);
    previewLiveBeautify();
  });
  radiusEl.addEventListener("change", () => {
    commitFieldWhenIdle(radiusEl, () => commitBeautifyNumber(radiusEl, "radius", 160));
  });
  for (const input of [paddingEl, radiusEl, templateEl]) {
    input.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        input.blur();
      }
    });
  }

  shadowEl.addEventListener("click", () => {
    if (shadowEl.disabled) {
      return;
    }
    if (applying) {
      replayClick(shadowEl);
      return;
    }
    void applyAppearance(
      {
        ...exportAppearance,
        beautify: { ...exportAppearance.beautify, shadow: shadowEl.getAttribute("aria-checked") !== "true" },
      },
      shadowEl,
    );
  });

  presetRoot.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    if (applying) {
      const pending = target.closest("button");
      if (pending instanceof HTMLButtonElement) {
        replayClick(pending);
      }
      return;
    }
    const button = target.closest("[data-beautify-preset]");
    if (!(button instanceof HTMLButtonElement) || button.disabled) {
      return;
    }
    const preset = button.dataset.beautifyPreset;
    if (!preset || preset === exportAppearance.beautify.preset) {
      return;
    }
    syncBeautifyErrors();
    void applyAppearance({
      ...exportAppearance,
      beautify: { ...exportAppearance.beautify, preset },
    });
  });

  closeEl.addEventListener("click", () => {
    void getCurrentWindow().close();
  });

  // 「退出」比「确认退出？」窄。先按确认文案留宽，第一次点击不再把旁边的说明挤窄。
  const quitWidthCache = new Map<string, string>();
  const reserveQuitWidth = (): void => {
    const parent = quitEl.parentElement;
    if (!parent || quitEl.getClientRects().length === 0) {
      return;
    }
    const key = currentLanguage();
    let width = quitWidthCache.get(key);
    if (!width) {
      const probe = quitEl.cloneNode(false);
      if (!(probe instanceof HTMLButtonElement)) {
        return;
      }
      probe.className = "choice danger";
      probe.style.position = "absolute";
      probe.style.visibility = "hidden";
      probe.style.pointerEvents = "none";
      probe.style.width = "auto";
      probe.style.minWidth = "0";
      probe.style.whiteSpace = "nowrap";
      parent.append(probe);
      let widest = 0;
      for (const text of [t("settings.about.quit_button"), t("settings.about.quit_confirm")]) {
        probe.textContent = text;
        widest = Math.max(widest, probe.getBoundingClientRect().width);
      }
      probe.remove();
      if (widest <= 0) {
        return;
      }
      width = `${Math.ceil(widest)}px`;
      quitWidthCache.set(key, width);
    }
    if (quitEl.style.minWidth !== width) {
      quitEl.style.minWidth = width;
    }
  };

  // 退出是一键结束全部贴图/热键的最高破坏性操作:两段式确认,首次点击只
  // 进入待确认(按钮文案切换、非模态、不弹窗),3 秒内再次点击才真正退出,
  // 超时或焦点移出自动还原。平时名称用旁边的「退出 Cropmark」;挂起后
  // 拿掉 aria-labelledby,读屏跟着按钮文案念「确认退出？」。dataset.i18n
  // 同步切换,语言重翻译不会把待确认文案改回常态文案。
  let quitArmed = false;
  let quitTimer = 0;
  const disarmQuit = (): void => {
    window.clearTimeout(quitTimer);
    if (!quitArmed) {
      return;
    }
    quitArmed = false;
    delete quitEl.dataset.armed;
    quitEl.dataset.i18n = "settings.about.quit_button";
    quitEl.textContent = t("settings.about.quit_button");
    quitEl.setAttribute("aria-labelledby", "quit-label");
  };
  quitEl.addEventListener("click", () => {
    if (quitArmed) {
      disarmQuit();
      void invoke("quit_app").catch(showInvokeError);
      return;
    }
    quitArmed = true;
    quitEl.dataset.armed = "true";
    quitEl.dataset.i18n = "settings.about.quit_confirm";
    quitEl.textContent = t("settings.about.quit_confirm");
    quitEl.removeAttribute("aria-labelledby");
    quitTimer = window.setTimeout(disarmQuit, 3000);
  });
  quitEl.addEventListener("blur", () => {
    disarmQuit();
  });

  languageRoot.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    if (applying) {
      const pending = target.closest("button");
      if (pending instanceof HTMLButtonElement) {
        replayClick(pending);
      }
      return;
    }
    const button = target.closest("[data-language-value]");
    if (!(button instanceof HTMLButtonElement) || button.disabled) {
      return;
    }
    const value = button.dataset.languageValue as LanguageSetting | undefined;
    if (!value || value === lastSettings?.language) {
      return;
    }
    void applyLanguageSetting(value);
  });

  // radio 组方向键漫游(R6)已提取到 src/a11y.ts 共享;此处仅绑定。
  languageRoot.addEventListener("keydown", (event) => {
    handleRadioGroupKeydown(event, languageRoot, "[data-language-value]");
  });
  themeRoot.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    const button = target.closest("[data-theme-value]");
    if (!(button instanceof HTMLButtonElement)) {
      return;
    }
    const value = button.dataset.themeValue as ThemeSetting | undefined;
    if (!value || value === getTheme()) {
      return;
    }
    setTheme(value);
    renderTheme(value);
  });
  themeRoot.addEventListener("keydown", (event) => {
    handleRadioGroupKeydown(event, themeRoot, "[data-theme-value]");
  });
  accentRoot.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    const button = target.closest("[data-accent-value]");
    if (!(button instanceof HTMLButtonElement)) {
      return;
    }
    const value = button.dataset.accentValue as AccentSetting | undefined;
    if (!value || !ACCENT_PRESETS.includes(value) || value === getAccent()) {
      return;
    }
    setAccent(value);
    renderAccent(value);
  });
  accentRoot.addEventListener("keydown", (event) => {
    handleRadioGroupKeydown(event, accentRoot, "[data-accent-value]");
  });
  presetRoot.addEventListener("keydown", (event) => {
    handleRadioGroupKeydown(event, presetRoot, "[data-beautify-preset]");
  });
  recordingFormatsEl.addEventListener("keydown", (event) => {
    if (!recordingSettings.enabled) {
      return;
    }
    handleRadioGroupKeydown(event, recordingFormatsEl, "[data-recording-format]");
  });

  recordingFpsEl.addEventListener("keydown", (event) => {
    if (!recordingSettings.enabled) {
      return;
    }
    handleRadioGroupKeydown(event, recordingFpsEl, "[data-recording-fps]");
  });

  switchEl.addEventListener("click", () => {
    if (applying) {
      replayClick(switchEl);
      return;
    }
    const next = switchEl.getAttribute("aria-checked") !== "true";
    setApplying(true, switchEl);
    void invoke<UiSettings>("set_autostart_enabled", { enabled: next })
      .then((settings) => {
        render(settings);
        // 系统要求批准/拒绝等场景后端回带 message,属失败语义,不报成功。
        if (!settings.autostart.message) {
          notifySaved();
        }
      })
      .catch(showInvokeError)
      .finally(() => {
        setApplying(false, switchEl);
      });
  });

  hotkeyRoot.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    if (applying) {
      const pending = target.closest("button");
      if (pending instanceof HTMLButtonElement) {
        replayClick(pending);
      }
      return;
    }
    const clearButton = target.closest("[data-hotkey-clear]");
    if (
      clearButton instanceof HTMLButtonElement &&
      clearButton.dataset.hotkeyClear &&
      clearButton.dataset.reserved !== "true"
    ) {
      void applyHotkey(clearButton.dataset.hotkeyClear as HotkeySlot, "");
      return;
    }
    const button = target.closest("[data-mode]");
    if (!(button instanceof HTMLButtonElement) || !button.dataset.mode) {
      return;
    }
    recording = button.dataset.mode as HotkeySlot;
    heldModifiers = [];
    void refresh();
  });

  const modifierParts = (event: KeyboardEvent): string[] => {
    const parts: string[] = [];
    if (event.ctrlKey) {
      parts.push("Ctrl");
    }
    if (event.altKey) {
      parts.push("Alt");
    }
    if (event.shiftKey) {
      parts.push("Shift");
    }
    if (event.metaKey) {
      parts.push("Super");
    }
    return parts;
  };

  const recordingButtonLabel = (): string =>
    heldModifiers.length > 0
      ? t("settings.hotkey.recording_partial", {
          keys: displayAccelerator(heldModifiers.join("+")),
        })
      : t("settings.hotkey.recording");

  // 只更新录制按钮文案,不走整表重渲染(整表会重建热键行)。
  const updateRecordingLabel = (): void => {
    if (!recording) {
      return;
    }
    const button = hotkeyRoot.querySelector<HTMLButtonElement>(`[data-mode="${recording}"]`);
    if (button) {
      button.textContent = recordingButtonLabel();
    }
  };

  const stopRecording = (): void => {
    recording = null;
    heldModifiers = [];
    void refresh();
  };

  window.addEventListener("keydown", (event) => {
    if (!recording) {
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    if (event.repeat) {
      return;
    }
    if (event.key === "Escape") {
      stopRecording();
      return;
    }
    const accelerator = acceleratorFromEvent(event);
    if (!accelerator) {
      // 纯修饰键不提交,只在按钮上实时回显已按下的组合。
      heldModifiers = modifierParts(event);
      updateRecordingLabel();
      return;
    }
    void applyHotkey(recording, accelerator);
  });

  // 松开修饰键时同步预览(其它键仍按住则显示剩余组合,全松开回到占位文案)。
  window.addEventListener("keyup", (event) => {
    if (!recording) {
      return;
    }
    heldModifiers = modifierParts(event);
    updateRecordingLabel();
  });

  // 窗口失焦即退出录制:覆盖层截图/Alt+Tab 切走时不把下一个按键留在录制态里。
  window.addEventListener("blur", () => {
    if (recording) {
      stopRecording();
    }
  });

  // Esc 分层(R9,对齐 preview):热键录制中 Esc 已由上面的捕获型监听器
  // 取消录制;待确认的退出只还原按钮;其余常态——输入框内先失焦,
  // 剩下情况关闭设置窗。
  window.addEventListener("keydown", (event) => {
    if (
      (event.ctrlKey || event.metaKey) &&
      !event.altKey &&
      !event.shiftKey &&
      event.key.toLowerCase() === "f" &&
      !recording
    ) {
      event.preventDefault();
      searchEl.focus();
      searchEl.select();
      return;
    }
    if (event.key !== "Escape" || event.defaultPrevented || recording || event.isComposing || event.keyCode === 229) {
      return;
    }
    if (quitArmed) {
      event.preventDefault();
      disarmQuit();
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

  // R19:关于组显示当前版本;读取失败时保持占位符,不阻塞其余设置。
  if (versionEl instanceof HTMLElement) {
    const navVersionEl = root.querySelector("[data-version-nav]");
    void getVersion()
      .then((version) => {
        versionEl.textContent = version;
        if (navVersionEl instanceof HTMLElement) {
          navVersionEl.textContent = `v${version}`;
        }
      })
      .catch(() => {
        versionEl.textContent = "—";
      });
  }

  // 首次读取完成前面板禁用并标 busy:控件不再按硬编码默认值闪现后被 refresh 改写。
  panelsRoot.inert = true;
  root.setAttribute("aria-busy", "true");
  void document.fonts.ready.then(() => {
    if (!root.isConnected) {
      return;
    }
    quitWidthCache.clear();
    reserveQuitWidth();
  });
  void refresh().finally(() => {
    panelsRoot.inert = false;
    root.setAttribute("aria-busy", "false");
  });

  // 启动检查只把版本记在后端。打开关于页时读出来,并在之后的检查改写时跟着变。
  const applyKnownUpdate = (version: string | null, fromLoad: boolean): void => {
    if (fromLoad && updateCheckResult) {
      return;
    }
    if (version) {
      updateCheckResult = { kind: "available", version };
    } else if (updateCheckResult?.kind === "available") {
      updateCheckResult = null;
    }
    renderUpdateStatus();
  };
  void listen<{ version: string | null }>("update-known", (event) => {
    applyKnownUpdate(event.payload.version, false);
  });
  void invoke<{ version: string | null } | null>("known_available_update")
    .then((known) => {
      applyKnownUpdate(known?.version ?? null, true);
    })
    .catch(() => undefined);

  // 语言切换:静态标签由 main 的 applyTranslations 更新;这里先按当前状态
  // 重渲染动态行(热键/开关/历史/语言选项/美化预设),再从后端重取一次
  // (热键错误/开机启动/无托盘提示由后端按新语言重新解析)。
  // 开关行的标题和说明不是 <label>。点文字或行内空白也拨动开关，不必瞄准 44px 轨道。
  root.addEventListener("click", (event) => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    const row = target.closest(".setting-row");
    if (!(row instanceof HTMLElement)) {
      return;
    }
    const sw = row.querySelector(".switch");
    if (!(sw instanceof HTMLButtonElement) || sw.disabled) {
      return;
    }
    if (target.closest("button, a, input, select, textarea")) {
      return;
    }
    // 点的是标题或说明，开关自己不会拿到焦点。先聚焦再拨动，键盘焦点环落在刚改的控件上。
    sw.focus();
    sw.click();
  });

  return () => {
    // 重渲染/卸载路径不再让成功提示定时器对着旧元素触发。
    window.clearTimeout(savedNoticeTimer);
    renderLogPath();
    if (lastSettings) {
      render(lastSettings);
    }
    void refresh();
  };
}

export function acceleratorFromEvent(event: KeyboardEvent): string | null {
  if (["Shift", "Control", "Alt", "Meta"].includes(event.key)) {
    return null;
  }
  const key = codeToKey(event.code);
  if (!key) {
    return null;
  }
  const parts: string[] = [];
  if (event.ctrlKey) {
    parts.push("Ctrl");
  }
  if (event.altKey) {
    parts.push("Alt");
  }
  if (event.shiftKey) {
    parts.push("Shift");
  }
  if (event.metaKey) {
    parts.push("Super");
  }
  parts.push(key);
  return parts.join("+");
}

const RESERVED_FILENAME_STEMS = new Set([
  "CON",
  "PRN",
  "AUX",
  "NUL",
  "COM1",
  "COM2",
  "COM3",
  "COM4",
  "COM5",
  "COM6",
  "COM7",
  "COM8",
  "COM9",
  "LPT1",
  "LPT2",
  "LPT3",
  "LPT4",
  "LPT5",
  "LPT6",
  "LPT7",
  "LPT8",
  "LPT9",
]);

/** 与 Rust `is_reserved` 对齐：展开占位符并去掉首尾空格和句点后，第一个句点前的名字是否为保留名。 */
function reservedFilenameStem(template: string): boolean {
  const expanded = template.replace(/\{(?:date|time|datetime|mode)\}/g, "x");
  const cleaned = expanded.replace(/[<>:"/\\|?*]/g, "_").replace(/^[ .]+|[ .]+$/g, "");
  const base = cleaned.split(".")[0] ?? "";
  if (base.includes("{")) {
    return false;
  }
  return RESERVED_FILENAME_STEMS.has(base.toUpperCase());
}

/** 与后端 filename_template 规则一致的实时示例名,让用户所见即所得。 */
function previewFilename(template: string): string {
  const now = new Date();
  const pad = (n: number): string => String(n).padStart(2, "0");
  const date = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
  const time = `${pad(now.getHours())}-${pad(now.getMinutes())}-${pad(now.getSeconds())}`;
  const datetime = `${date}_${time}`;
  const fallback = `Cropmark_${datetime}.png`;
  const raw = template.trim();
  if (!raw) {
    return fallback;
  }
  const expanded = raw
    .replaceAll("{date}", date)
    .replaceAll("{time}", time)
    .replaceAll("{datetime}", datetime)
    .replaceAll("{mode}", "region")
    .replaceAll("{seq}", "001");
  let cleaned = expanded.replace(/[<>:"/\\|?*]/g, "_").replace(/^[ .]+|[ .]+$/g, "");
  if (!cleaned) {
    return fallback;
  }
  const stem = cleaned.split(".")[0] ?? "";
  if (RESERVED_FILENAME_STEMS.has(stem.toUpperCase())) {
    cleaned = `${cleaned}_`;
  }
  return `${cleaned}.png`;
}

type ModifierKind = "ctrl" | "alt" | "shift" | "meta";

function modifierKind(token: string): ModifierKind | null {
  switch (token.toLowerCase()) {
    case "ctrl":
    case "control":
      return "ctrl";
    case "alt":
    case "option":
      return "alt";
    case "shift":
      return "shift";
    case "super":
    case "meta":
    case "cmd":
    case "command":
    case "win":
    case "windows":
      return "meta";
    default:
      return null;
  }
}

/** 读屏用的键名。Mac 说 Control / Option / Command,不说 Ctrl / Alt / Super。 */
function modifierWord(token: string): string {
  switch (modifierKind(token)) {
    case "ctrl":
      return isApplePlatform() ? "Control" : "Ctrl";
    case "alt":
      return isApplePlatform() ? "Option" : "Alt";
    case "shift":
      return "Shift";
    case "meta":
      if (isApplePlatform()) {
        return "Command";
      }
      return navigator.platform.includes("Win") ? "Win" : "Super";
    default:
      return token;
  }
}

/** 键帽上的字。Mac 用系统修饰符符号,顺序与存储一致:⌃ ⌥ ⇧ ⌘。 */
function modifierGlyph(token: string): string {
  if (!isApplePlatform()) {
    return modifierWord(token);
  }
  switch (modifierKind(token)) {
    case "ctrl":
      return "⌃";
    case "alt":
      return "⌥";
    case "shift":
      return "⇧";
    case "meta":
      return "⌘";
    default:
      return token;
  }
}

function acceleratorParts(accelerator: string): string[] {
  return accelerator
    .split("+")
    .map((part) => part.trim())
    .filter((part) => part.length > 0)
    .map((part) => modifierGlyph(part));
}

function spokenAccelerator(accelerator: string): string {
  return accelerator
    .split("+")
    .map((part) => part.trim())
    .filter((part) => part.length > 0)
    .map((part) => modifierWord(part))
    .join("+");
}

export function displayAccelerator(accelerator: string): string {
  const parts = acceleratorParts(accelerator);
  // 非 Mac 在加号后插入零宽空格,长组合从加号处折行,不再从 Ctrl 中间断开。
  return isApplePlatform() ? parts.join("") : parts.join("+\u200b");
}

/** 把加速键拆成键帽。Mac 上每枚修饰键是一个符号,和菜单栏的写法一致。 */
export function appendKeycaps(host: HTMLElement, accelerator: string): void {
  host.replaceChildren();
  host.classList.add("has-keycaps");
  for (const part of acceleratorParts(accelerator)) {
    const key = document.createElement("kbd");
    key.className = "keycap";
    key.textContent = part;
    host.append(key);
  }
}

function codeToKey(code: string): string | null {
  if (/^Key[A-Z]$/.test(code)) {
    return code.slice(3);
  }
  if (/^Digit[0-9]$/.test(code)) {
    return code.slice(5);
  }
  if (/^F([1-9]|1[0-2])$/.test(code)) {
    return code;
  }
  const extra: Record<string, string> = {
    PrintScreen: "PrintScreen",
    Space: "Space",
    Minus: "-",
    Equal: "=",
    BracketLeft: "[",
    BracketRight: "]",
    Backslash: "\\",
    Semicolon: ";",
    Quote: "'",
    Comma: ",",
    Period: ".",
    Slash: "/",
    Backquote: "`",
    ArrowUp: "Up",
    ArrowDown: "Down",
    ArrowLeft: "Left",
    ArrowRight: "Right",
    Escape: "Esc",
    Tab: "Tab",
    Enter: "Enter",
    Backspace: "Backspace",
    Delete: "Delete",
    Home: "Home",
    End: "End",
    PageUp: "PageUp",
    PageDown: "PageDown",
  };
  return extra[code] ?? null;
}
