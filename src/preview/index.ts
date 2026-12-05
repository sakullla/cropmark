import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { handleRadioGroupKeydown } from "../a11y";
import {
  annotationToolForKey,
  clampFloatingPanel,
  isAnnotationTool,
  mountAnnotationEditor,
  readAnnotationDefaults,
  resolveCanvasColor,
  type Annotation,
  type AnnotationEditor,
  type AnnotationTool,
} from "../annotation";
import { applyTranslations, commandKeyLabel, currentLanguage, t, type CatalogKey } from "../i18n";
import { BUTTON_FLASH_MS } from "../feedback";
import { icons } from "../icons";
import { mountOcrModel, type OcrDocument, type OcrModel } from "../ocr";
import { REGION_TOOL_FIELDS, type RegionTools } from "../settings/region-tools";
import { mountQrModel, type QrModel } from "../qr";
import { onThemeChanged } from "../theme";
import { mountOcrLayout } from "./ocr-layout";
import "./preview.css";

interface PreviewFrame {
  width: number;
  height: number;
  scale: number;
}

/** R6:旋转/裁剪命令返回的重基结果;坐标已由 Rust 按同一变换重映射。 */
interface PreviewTransformResult {
  width: number;
  height: number;
  annotations: Annotation[];
  ocr: OcrDocument | null;
  canUndo: boolean;
  canRedo: boolean;
}

/** R6:裁剪最小边长(物理像素),与 Rust `session::MIN_CROP_EDGE` 一致。 */
const MIN_CROP_EDGE = 8;

/** 缩放档位:一个图像像素对多少物理像素。 */
const ZOOM_STEPS = [0.1, 0.25, 0.5, 0.75, 1, 1.5, 2, 3, 4, 6, 8];

/** 设置还没读到时先不放工具，避免关闭项在挂载瞬间闪一下。 */
const PREVIEW_TOOL_DEFAULTS: RegionTools = {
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
  pin: true,
  ocr: true,
  qr: false,
};
/** 裁剪确认条离画面边缘的间距,与样式里的 12px 悬浮一致。 */
const CROP_BAR_INSET = 12;
/** 与 app.css 亮色 --accent 一致;令牌缺失时的最终回退。 */
const FALLBACK_CROP_EDGE = "#3154e8";

const QUICK_BEAUTIFY_PRESETS: Array<{ id: string; labelKey: CatalogKey }> = [
  { id: "paper", labelKey: "settings.export.preset.paper" },
  { id: "slate", labelKey: "settings.export.preset.slate" },
  { id: "ink", labelKey: "settings.export.preset.ink" },
  { id: "dawn", labelKey: "settings.export.preset.dawn" },
  { id: "ocean", labelKey: "settings.export.preset.ocean" },
  { id: "dusk", labelKey: "settings.export.preset.dusk" },
];

type NoteKind = "success" | "feedback" | "error" | "plain";

// R3 导出:格式由保存对话框返回的扩展名决定,前端只负责质量档位;
// 默认 PNG(后端 lastFormat 默认 png),质量档位仅 JPEG/WebP 生效。
type ExportFormat = "png" | "jpeg" | "webp";
type ExportQuality = "high" | "medium" | "low";

const SAVE_QUALITIES: Array<{
  value: ExportQuality;
  labelKey: CatalogKey;
  titleKey: CatalogKey;
}> = [
  { value: "high", labelKey: "preview.quality.high", titleKey: "preview.quality.high_title" },
  { value: "medium", labelKey: "preview.quality.medium", titleKey: "preview.quality.medium_title" },
  { value: "low", labelKey: "preview.quality.low", titleKey: "preview.quality.low_title" },
];

export function mountPreview(root: HTMLElement): () => void {
  root.className = "preview-root";
  root.dataset.tool = "arrow";
  root.dataset.previewZoom = "fit";
  root.innerHTML = `
    <header class="preview-titlebar">
      <div class="brand" data-drag-handle data-tauri-drag-region>
        <span class="mark" aria-hidden="true"></span>
      </div>
      <p class="preview-note is-feedback" role="status" data-drag-handle data-tauri-drag-region><span class="preview-note-text" data-note-text>${t("preview.note.loading")}</span></p>
      <span class="preview-titlebar-spacer" data-drag-handle data-tauri-drag-region aria-hidden="true"></span>
      <div class="preview-actions preview-toolbar" data-preview-toolbar data-tauri-drag-region="false">
        <button type="button" class="preview-named" data-action="capture-again" hidden data-i18n-title="preview.action.again_title" data-i18n-aria-label="preview.action.again" aria-label="再来一次" data-tauri-drag-region="false">${icons.redo}<span data-i18n="preview.action.again">再来一次</span></button>
        <button type="button" class="preview-named" data-action="copy-ocr-all" hidden data-i18n-title="preview.action.copy_all" data-i18n-aria-label="preview.action.copy_all" aria-label="复制全部" data-tauri-drag-region="false">${icons.copy}<span data-i18n="preview.action.copy_all">复制全部</span></button>
        <button type="button" class="preview-named" data-action="pin" data-i18n-title="preview.action.pin_title" data-i18n-aria-label="preview.action.pin" aria-label="贴图" data-tauri-drag-region="false">${icons.pin}<span data-i18n="preview.action.pin">贴图</span></button>
        <button type="button" class="preview-named" data-action="update-pin" data-i18n-title="preview.action.update_pin_title" data-i18n-aria-label="preview.action.update_pin" aria-label="更新贴图" hidden data-tauri-drag-region="false">${icons.annotate}<span data-i18n="preview.action.update_pin">更新贴图</span></button>
        <div class="preview-save" data-save-quality-root>
          <div class="preview-save-split">
            <button type="button" class="preview-named" data-action="save" data-i18n-title="preview.action.save_title" data-tauri-drag-region="false">${icons.save}<span data-i18n="preview.action.save">保存</span></button>
            <button type="button" class="preview-save-caret preview-named" data-action="toggle-quality" data-i18n-title="preview.quality.group" data-i18n-aria-label="preview.quality.group" aria-label="保存质量" aria-haspopup="menu" aria-expanded="false" data-tauri-drag-region="false">${icons.chevronDown}</button>
          </div>
          <div class="preview-quality-panel" data-save-quality-panel hidden>
            <span class="style-label" data-i18n="preview.quality.label">质量</span>
            <div class="style-options" role="menu" data-i18n-aria-label="preview.quality.group" aria-label="保存质量">
              ${SAVE_QUALITIES.map(
                ({ value, labelKey, titleKey }) =>
                  `<button type="button" role="menuitemradio" aria-checked="${value === "high"}" data-save-quality="${value}" data-tooltip="${t(titleKey)}">${t(labelKey)}</button>`,
              ).join("")}
            </div>
          </div>
        </div>
        <button type="button" class="primary preview-named" data-action="copy" data-i18n-title="preview.action.copy_title" data-tauri-drag-region="false">${icons.copy}<span data-i18n="preview.action.copy">复制</span></button>
      </div>
      <button type="button" class="preview-close icon-btn" data-action="close" data-i18n-aria-label="preview.close" aria-label="关闭">${icons.close}</button>
    </header>
    <div class="preview-body">
      <aside class="preview-rail preview-toolbar" data-preview-toolbar data-tauri-drag-region="false">
        <div class="preview-tools" role="toolbar" aria-orientation="vertical" data-annotation-toolbar data-i18n-aria-label="preview.toolbar_group" aria-label="标注" data-tauri-drag-region="false"></div>
        <span class="preview-rail-sep" aria-hidden="true"></span>
        <div class="preview-action-group" data-tauri-drag-region="false">
          <button type="button" class="preview-named" data-tool="ocr" hidden aria-pressed="false" data-i18n-title="preview.action.ocr_title" data-i18n-aria-label="preview.action.ocr" aria-label="取字" data-tauri-drag-region="false">${icons.ocr}</button>
          <button type="button" class="preview-named" data-tool="qr" hidden aria-pressed="false" data-i18n-title="preview.action.qr_title" data-i18n-aria-label="preview.action.qr" aria-label="识别二维码" data-tauri-drag-region="false">${icons.qr}</button>
          <button type="button" class="preview-named" data-action="crop" aria-pressed="false" data-i18n-title="preview.action.crop_title" data-i18n-aria-label="preview.action.crop" aria-label="裁剪" data-tauri-drag-region="false">${icons.crop}</button>
          <button type="button" class="preview-named" data-action="rotate-left" data-i18n-title="preview.action.rotate_left_title" data-i18n-aria-label="preview.action.rotate_left" aria-label="左旋 90°" data-tauri-drag-region="false">${icons.rotateLeft}</button>
          <button type="button" class="preview-named" data-action="rotate-right" data-i18n-title="preview.action.rotate_right_title" data-i18n-aria-label="preview.action.rotate_right" aria-label="右旋 90°" data-tauri-drag-region="false">${icons.rotateRight}</button>
        </div>
      </aside>
      <div class="preview-workspace">
        <div class="preview-context preview-toolbar" data-preview-toolbar data-preview-context data-tauri-drag-region="false">
          <div class="preview-context-style" data-preview-style></div>
          <div class="preview-context-right">
            <div class="preview-beautify-bar" data-beautify-bar>
              <button type="button" class="preview-beautify-toggle" data-action="toggle-beautify" aria-pressed="false" data-i18n-title="preview.beautify.toggle_title" data-i18n-aria-label="preview.beautify.toggle_title">${icons.beautify}<span data-i18n="preview.beautify.toggle">美化</span></button>
              <div class="preview-beautify-presets" data-quick-beautify-presets hidden>
                ${QUICK_BEAUTIFY_PRESETS.map(
                  ({ id, labelKey }) =>
                    `<button type="button" class="preview-beautify-swatch" data-quick-beautify-preset="${id}" aria-pressed="false" data-i18n-title="preview.beautify.preset_title" data-i18n-title-params='{"preset":"${t(labelKey)}"}' aria-label="${t(labelKey)}"></button>`,
                ).join("")}
              </div>
            </div>
            <span class="preview-context-sep" aria-hidden="true"></span>
            <div class="preview-context-history" data-preview-history></div>
          </div>
        </div>
        <div class="preview-stage">
          <div class="preview-image-pane">
            <div class="preview-frame">
              <div class="preview-load-state" data-preview-load-state role="status">
                <span class="progress" data-load-spinner aria-hidden="true"></span>
                <span data-load-label data-i18n="preview.note.loading">${t("preview.note.loading")}</span>
                <button type="button" data-action="retry-preview" data-i18n="overlay.retry" hidden>${t("overlay.retry")}</button>
              </div>
              <div class="preview-output" data-beautify-output>
                <canvas role="img" data-i18n-aria-label="preview.canvas_label" aria-label="截图预览"></canvas>
              </div>
              <div class="preview-crop-bar" data-crop-bar hidden>
                <span class="preview-crop-hint" data-i18n="preview.crop.hint">${t("preview.crop.hint")}</span>
                <span class="preview-crop-size" data-crop-size></span>
                <span class="preview-crop-confirm-wrap">
                  <button type="button" class="primary" data-crop-action="confirm" data-i18n="preview.crop.confirm">${t("preview.crop.confirm")}</button>
                </span>
                <span class="preview-crop-confirm-wrap">
                  <button type="button" data-crop-action="cancel" data-i18n="preview.crop.cancel">${t("preview.crop.cancel")}</button>
                </span>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
    <footer class="preview-statusbar">
      <span class="preview-dimensions" data-preview-dimensions aria-live="polite"></span>
      <div class="preview-shortcuts" aria-hidden="true">
        <span class="preview-shortcut"><kbd>${commandKeyLabel()}</kbd><kbd>C</kbd><span data-i18n="preview.shortcuts.copy">复制</span></span>
        <span class="preview-shortcut"><kbd>${commandKeyLabel()}</kbd><kbd>S</kbd><span data-i18n="preview.shortcuts.save">保存</span></span>
        <span class="preview-shortcut"><kbd>I</kbd><span data-i18n="preview.shortcuts.pin">贴图</span></span>
        <span class="preview-shortcut"><kbd>V</kbd><span data-i18n="preview.shortcuts.crop">裁剪</span></span>
        <span class="preview-shortcut preview-shortcut-pan" data-pan-hint hidden><kbd>Space</kbd><span data-i18n="preview.shortcuts.pan">空格拖移</span></span>
      </div>
      <div class="preview-zoom" role="group" data-i18n-aria-label="preview.zoom.label">
        <button type="button" class="preview-zoom-step" data-zoom-step="-1" data-i18n-title="preview.zoom.out" data-i18n-aria-label="preview.zoom.out" aria-label="缩小">${icons.minus}</button>
        <button type="button" class="preview-zoom-value" data-zoom-value data-i18n-title="preview.zoom.toggle_title" aria-live="polite"></button>
        <button type="button" class="preview-zoom-step" data-zoom-step="1" data-i18n-title="preview.zoom.in" data-i18n-aria-label="preview.zoom.in" aria-label="放大">${icons.plus}</button>
        <span class="preview-zoom-sep" aria-hidden="true"></span>
        <button type="button" data-preview-zoom="fit" aria-pressed="true" data-i18n="preview.zoom.fit" data-i18n-title="preview.zoom.fit_title" data-i18n-aria-label="preview.zoom.fit_title">适应窗口</button>
        <button type="button" data-preview-zoom="actual" aria-pressed="false" data-i18n-title="preview.zoom.actual" data-i18n-aria-label="preview.zoom.actual">100%</button>
      </div>
    </footer>
  `;

  const canvas = root.querySelector("canvas");
  const outputEl = root.querySelector("[data-beautify-output]");
  const note = root.querySelector(".preview-note");
  const noteTextEl = root.querySelector("[data-note-text]");
  const frameEl = root.querySelector(".preview-frame");
  const stageEl = root.querySelector(".preview-stage");
  const toolbarEl = root.querySelector("[data-annotation-toolbar]");
  const styleDockEl = root.querySelector("[data-preview-style]");
  const historyDockEl = root.querySelector("[data-preview-history]");
  const beautifyToggleBtn = root.querySelector("[data-action=toggle-beautify]");
  const quickBeautifyPresetsEl = root.querySelector("[data-quick-beautify-presets]");
  const panHintEl = root.querySelector("[data-pan-hint]");
  const zoomValueEl = root.querySelector("[data-zoom-value]");
  const copyAllBtn = root.querySelector("[data-action=copy-ocr-all]");
  const ocrBtn = root.querySelector("[data-tool=ocr]");
  const qrBtn = root.querySelector("[data-tool=qr]");
  const rotateLeftBtn = root.querySelector("[data-action=rotate-left]");
  const rotateRightBtn = root.querySelector("[data-action=rotate-right]");
  const cropBtn = root.querySelector("[data-action=crop]");
  const againBtn = root.querySelector("[data-action=capture-again]");
  const cropBar = root.querySelector("[data-crop-bar]");
  const cropSizeEl = root.querySelector("[data-crop-size]");
  const cropHintEl = root.querySelector(".preview-crop-hint");
  const cropConfirmBtn = root.querySelector("[data-crop-action=confirm]");
  const cropCancelBtn = root.querySelector("[data-crop-action=cancel]");
  const pinBtn = root.querySelector("[data-action=pin]");
  const updatePinBtn = root.querySelector("[data-action=update-pin]");
  const saveQualityRoot = root.querySelector("[data-save-quality-root]");
  const saveQualityPanel = root.querySelector("[data-save-quality-panel]");
  const saveQualityToggle = root.querySelector("[data-action=toggle-quality]");
  if (
    !(canvas instanceof HTMLCanvasElement) ||
    !(outputEl instanceof HTMLElement) ||
    !(note instanceof HTMLElement) ||
    !(noteTextEl instanceof HTMLElement) ||
    !(frameEl instanceof HTMLElement) ||
    !(stageEl instanceof HTMLElement) ||
    !(toolbarEl instanceof HTMLElement) ||
    !(styleDockEl instanceof HTMLElement) ||
    !(historyDockEl instanceof HTMLElement) ||
    !(beautifyToggleBtn instanceof HTMLButtonElement) ||
    !(quickBeautifyPresetsEl instanceof HTMLElement) ||
    !(panHintEl instanceof HTMLElement) ||
    !(zoomValueEl instanceof HTMLButtonElement) ||
    !(copyAllBtn instanceof HTMLButtonElement) ||
    !(ocrBtn instanceof HTMLButtonElement) ||
    !(qrBtn instanceof HTMLButtonElement) ||
    !(rotateLeftBtn instanceof HTMLButtonElement) ||
    !(rotateRightBtn instanceof HTMLButtonElement) ||
    !(cropBtn instanceof HTMLButtonElement) ||
    !(againBtn instanceof HTMLButtonElement) ||
    !(cropBar instanceof HTMLElement) ||
    !(cropSizeEl instanceof HTMLElement) ||
    !(cropHintEl instanceof HTMLElement) ||
    !(cropConfirmBtn instanceof HTMLButtonElement) ||
    !(cropCancelBtn instanceof HTMLButtonElement) ||
    !(pinBtn instanceof HTMLButtonElement) ||
    !(updatePinBtn instanceof HTMLButtonElement) ||
    !(saveQualityRoot instanceof HTMLElement) ||
    !(saveQualityPanel instanceof HTMLElement) ||
    !(saveQualityToggle instanceof HTMLButtonElement)
  ) {
    return () => undefined;
  }
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    return () => undefined;
  }

  let frame: PreviewFrame | null = null;
  let source: HTMLCanvasElement | null = null;
  // R21:标注层(共享模块)持有图元/撤销栈/文字编辑;R2:取字走共享 OCR 模型。
  let editor: AnnotationEditor | null = null;
  let ocrModel: OcrModel | null = null;
  // R4:二维码识别走共享 QR 模型(与冻结帧工作区同一实现,互斥激活)。
  let qrModel: QrModel | null = null;
  let busy = false;
  let loading = true;
  // 提示条的来源:词条键可在语言切换后重渲染,不透明文案(宿主错误串)保持原样。
  let noteSource: { key: CatalogKey | null; params?: Record<string, string | number>; text: string } | null =
    null;
  let noteKind: NoteKind = "feedback";
  let copiedSource: { key: CatalogKey | null; params?: Record<string, string | number>; text: string } =
    { key: "preview.copied_clean", text: "" };
  let copiedKind: NoteKind = "success";
  // R21:选区即时标注随帧带入时,提示条以「携带说明 + 复制状态」合并显示;
  // 二者共用同一元素,分两次写入会互相覆盖(review P3)。
  let carriedNoteSource: { key: CatalogKey; params?: Record<string, string | number> } | null = null;
  // 贴图再标注(R9):非空表示本会话由贴图进入,确认后写回该 label。
  let writebackLabel: string | null = null;
  let saveQuality: ExportQuality = "high";
  // R9:美化只包在显示层外:画布位图保持冻帧尺寸,标注坐标不平移。
  let applyBeautify = false;
  let beautifyOptions: BeautifyOptions = { ...DEFAULT_BEAUTIFY };
  let storedFilenameTemplate = "";
  let storedUseFilenameTemplate = false;
  let beautifySaving = false;
  // R6:预览旋转/裁剪。裁剪为画布拖选 + 确认/取消;变换由 Rust 按同一仿射
  // 重基帧、标注与取字;撤销/重做在标注编辑器栈为空时回退会话级快照。
  let cropping = false;
  let cropDragging = false;
  let cropStart: Point | null = null;
  let cropCurrent: Point | null = null;
  // 放大浏览时的手抓拖移(Space + 左键 或 中键拖移)。
  let spacePanReady = false;
  let panDrag: { startX: number; startY: number; scrollLeft: number; scrollTop: number } | null = null;
  // R7:长截图预览提供「再来一次」;随 `get_preview_context` 判定并跟随功能开关。
  let longCaptureAgain = false;
  // R2:录制内容不做旋转/裁剪变换;随会话模式判定,禁用时给出原因词条。
  let recordingContent = false;
  let transformUndo = false;
  let transformRedo = false;
  // 主题/强调色可能随时在设置窗切换:按需读取当前令牌,画布绘制实时跟随。
  const resolveCropEdgeColor = (): string =>
    resolveCanvasColor(getComputedStyle(root).getPropertyValue("--accent"), FALLBACK_CROP_EDGE);
  const resolveCropDimColor = (): string =>
    resolveCanvasColor(getComputedStyle(root).getPropertyValue("--crop-dim"), "rgba(2, 6, 23, 0.55)");
  const resolveBeautifyShadowColor = (): string =>
    resolveCanvasColor(
      getComputedStyle(root).getPropertyValue("--beautify-shadow"),
      "rgba(15, 23, 42, 0.38)",
    );

  // 画布工具标记:裁剪 > 取字 > 二维码 > 标注当前工具(与按钮高亮一致)。
  const syncToolDataset = (): void => {
    root.dataset.tool = cropping
      ? "crop"
      : ocrModel?.active
        ? "ocr"
        : qrModel?.active
          ? "qr"
          : (editor?.tool() ?? "arrow");
  };

  // 裁剪框(Frame 物理像素):拖选两端点四舍五入并钳制在画面内;空拖选返回 null。
  const cropRect = (): { x: number; y: number; width: number; height: number } | null => {
    if (!cropStart || !cropCurrent || canvas.width === 0 || canvas.height === 0) {
      return null;
    }
    const left = Math.round(clamp(Math.min(cropStart.x, cropCurrent.x), 0, canvas.width));
    const top = Math.round(clamp(Math.min(cropStart.y, cropCurrent.y), 0, canvas.height));
    const right = Math.round(clamp(Math.max(cropStart.x, cropCurrent.x), 0, canvas.width));
    const bottom = Math.round(clamp(Math.max(cropStart.y, cropCurrent.y), 0, canvas.height));
    if (right <= left || bottom <= top) {
      return null;
    }
    return { x: left, y: top, width: right - left, height: bottom - top };
  };

  // 裁剪遮罩:未拖选时整幅压暗,拖选后保留选区明亮、绘裁切角标与三分参考线。
  const paintCropOverlay = (): void => {
    if (!cropping) {
      return;
    }
    ctx.save();
    ctx.fillStyle = resolveCropDimColor();
    const rect = cropRect();
    if (!rect) {
      ctx.fillRect(0, 0, canvas.width, canvas.height);
    } else {
      ctx.fillRect(0, 0, canvas.width, rect.y);
      ctx.fillRect(0, rect.y, rect.x, rect.height);
      ctx.fillRect(rect.x + rect.width, rect.y, canvas.width - rect.x - rect.width, rect.height);
      ctx.fillRect(0, rect.y + rect.height, canvas.width, canvas.height - rect.y - rect.height);
      const line = Math.max(1.25, canvas.width / 820);
      const tooSmall = rect.width < MIN_CROP_EDGE || rect.height < MIN_CROP_EDGE;
      const edgeColor = tooSmall
        ? resolveCanvasColor(getComputedStyle(root).getPropertyValue("--danger"), "#cf303e")
        : resolveCropEdgeColor();
      // 三分构图参考细线:仅在有效且足够大的裁剪框内轻柔绘制。
      if (!tooSmall && rect.width >= 48 && rect.height >= 48) {
        ctx.strokeStyle = "rgba(255, 255, 255, 0.32)";
        ctx.lineWidth = Math.max(1, line * 0.75);
        ctx.beginPath();
        const x1 = rect.x + rect.width / 3;
        const x2 = rect.x + (rect.width * 2) / 3;
        const y1 = rect.y + rect.height / 3;
        const y2 = rect.y + (rect.height * 2) / 3;
        ctx.moveTo(x1, rect.y);
        ctx.lineTo(x1, rect.y + rect.height);
        ctx.moveTo(x2, rect.y);
        ctx.lineTo(x2, rect.y + rect.height);
        ctx.moveTo(rect.x, y1);
        ctx.lineTo(rect.x + rect.width, y1);
        ctx.moveTo(rect.x, y2);
        ctx.lineTo(rect.x + rect.width, y2);
        ctx.stroke();
      }
      ctx.strokeStyle = edgeColor;
      ctx.lineWidth = line;
      // 线宽大于选区时不要向内收成负宽，红边仍贴在裁剪框上。
      const inset = Math.min(line / 2, rect.width / 2, rect.height / 2);
      ctx.strokeRect(
        rect.x + inset,
        rect.y + inset,
        Math.max(rect.width - inset * 2, 1),
        Math.max(rect.height - inset * 2, 1),
      );
      // 四角裁切标记:呼应 Cropmark 品牌标识,清晰界定裁剪角点。
      const arm = Math.min(Math.max(10, line * 8), rect.width * 0.35, rect.height * 0.35);
      if (arm >= 4) {
        const bracketWidth = Math.max(2.5, line * 2.2);
        const half = Math.min(bracketWidth / 2, rect.width / 2, rect.height / 2);
        const l = rect.x + half;
        const tY = rect.y + half;
        const r = rect.x + rect.width - half;
        const b = rect.y + rect.height - half;
        ctx.strokeStyle = edgeColor;
        ctx.lineWidth = bracketWidth;
        ctx.lineCap = "square";
        ctx.beginPath();
        ctx.moveTo(l, tY + arm);
        ctx.lineTo(l, tY);
        ctx.lineTo(l + arm, tY);
        ctx.moveTo(r - arm, tY);
        ctx.lineTo(r, tY);
        ctx.lineTo(r, tY + arm);
        ctx.moveTo(l, b - arm);
        ctx.lineTo(l, b);
        ctx.lineTo(l + arm, b);
        ctx.moveTo(r - arm, b);
        ctx.lineTo(r, b);
        ctx.lineTo(r, b - arm);
        ctx.stroke();
      }
    }
    ctx.restore();
  };

  const noteText = (source: {
    key: CatalogKey | null;
    params?: Record<string, string | number>;
    text: string;
  }): string => (source.key ? t(source.key, source.params) : source.text);

  const renderNote = (): void => {
    if (!noteSource) {
      return;
    }
    // 携带说明只装饰「已复制」状态提示(它是帧级信息,与工具提示无关)。
    const carried = carriedNoteSource;
    const prefix =
      carried !== null && noteSource === copiedSource ? `${t(carried.key, carried.params)} ` : "";
    const text = `${prefix}${noteText(noteSource)}`;
    noteTextEl.textContent = text;
    note.classList.toggle("is-success", noteKind === "success");
    note.classList.toggle("is-feedback", noteKind === "feedback");
    note.classList.toggle("is-error", noteKind === "error");
    // 错误态两件兜底:全文进悬停气泡(钳制在 .preview-note-text,本体
    // overflow:visible 让气泡能伸出);裸 data-tauri-drag-region 会被注入的
    // drag.js(isDragRegion 对裸属性按元素自身命中启动拖动并 preventDefault)
    // 拦截 mousedown,显式置 "false" 才能让 user-select:text 真正可用。
    if (noteKind === "error") {
      note.dataset.tooltip = text;
      note.dataset.tauriDragRegion = "false";
      note.removeAttribute("title");
    } else {
      delete note.dataset.tooltip;
      note.dataset.tauriDragRegion = "";
      syncNoteOverflowTitle();
    }
  };

  // 标题栏提示是单行省略。拖动区上的系统提示经常不出现，截断时改用悬停气泡。
  const syncNoteOverflowTitle = (): void => {
    if (noteKind === "error") {
      note.removeAttribute("title");
      return;
    }
    const text = noteTextEl.textContent ?? "";
    const truncated =
      text.length > 0 &&
      (note.scrollWidth > note.clientWidth + 1 ||
        noteTextEl.scrollWidth > noteTextEl.clientWidth + 1);
    note.removeAttribute("title");
    if (truncated) {
      note.dataset.tooltip = text;
    } else {
      delete note.dataset.tooltip;
    }
  };
  const noteOverflowObserver = new ResizeObserver(() => {
    syncNoteOverflowTitle();
  });
  noteOverflowObserver.observe(note);
  // 保存或复制时转圈占掉一行宽度，提示盒本身不变宽。只观察外层会漏掉内层被挤出省略号的情况。
  noteOverflowObserver.observe(noteTextEl);

  const setNoteSource = (
    source: { key: CatalogKey | null; params?: Record<string, string | number>; text: string },
    kind: NoteKind = "feedback",
  ): void => {
    noteSource = source;
    noteKind = kind;
    renderNote();
  };

  const setNote = (text: string, kind: NoteKind = "feedback"): void => {
    setNoteSource({ key: null, text }, kind);
  };

  const setNoteKey = (
    key: CatalogKey,
    params?: Record<string, string | number>,
    kind: NoteKind = "feedback",
  ): void => {
    setNoteSource({ key, params, text: "" }, kind);
  };

  // 「已复制」提示携带来源样式(成功/失败/未自动复制);切换工具重绘时
  // 沿用原 kind,不让 feedback 提示被固定改写成成功色。携带标注说明
  // (`carriedNoteSource`)只跟随复制状态提示,不覆盖其它提示。
  const setCopied = (
    source: { key: CatalogKey | null; params?: Record<string, string | number>; text: string },
    kind: NoteKind,
  ): void => {
    copiedSource = source;
    copiedKind = kind;
    setNoteSource(source, kind);
  };

  // 诊断面:未捕获的脚本错误与 Promise 拒绝直接显现在提示条,避免"按钮点了没反应"无处可查。
  window.addEventListener("error", (event) => {
    setNoteKey("preview.error.ui", { message: String(event.message ?? t("preview.error.unknown")).slice(0, 80) }, "error");
  });
  window.addEventListener("unhandledrejection", (event) => {
    const reason = event.reason instanceof Error ? event.reason.message : String(event.reason);
    setNoteKey("preview.error.action", { message: reason.slice(0, 80) }, "error");
  });

  let paintFrame = 0;
  const paint = (): void => {
    if (!source) {
      return;
    }
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    ctx.drawImage(source, 0, 0);
    editor?.paint(ctx);
    applyBeautifyChrome();
    ocrModel?.paint(ctx);
    paintCropOverlay();
  };
  // 输入与模型通知可能在同一帧触发多次,只按显示器刷新节奏绘制最新状态。
  const redraw = (): void => {
    if (paintFrame) return;
    paintFrame = requestAnimationFrame(() => {
      paintFrame = 0;
      paint();
    });
  };

  const physicalPoint = (event: MouseEvent): Point => {
    const rect = canvas.getBoundingClientRect();
    const scaleX = canvas.width / Math.max(rect.width, 1);
    const scaleY = canvas.height / Math.max(rect.height, 1);
    return {
      x: clamp((event.clientX - rect.left) * scaleX, 0, canvas.width),
      y: clamp((event.clientY - rect.top) * scaleY, 0, canvas.height),
    };
  };

  let enabledAnnotation = new Set<AnnotationTool>();

  // 取字/二维码工具按钮与顶部「复制全部」随共享模型状态同步;退出识别后把
  // 画布工具标记与工具条高亮还给标注编辑器当前工具,并撤掉识别提示。
  const ocrLayout = mountOcrLayout(stageEl);
  let ocrWasActive = false;
  let qrWasActive = false;
  let recognitionNoticeActive = false;
  // 窄窗口会把开关收进菜单并改成 menuitemcheckbox。选中态两边都要写上。
  const markPressed = (button: HTMLButtonElement, pressed: boolean): void => {
    const value = pressed ? "true" : "false";
    button.setAttribute("aria-pressed", value);
    if (button.getAttribute("role") === "menuitemcheckbox") {
      button.setAttribute("aria-checked", value);
    }
  };
  // 取字/二维码状态签名:图上拖橡皮筋时 onChange 每个鼠标事件都到,但影响
  // 工具条布局的状态(激活态/可复制)不变。签名不变时只保留画布重绘,
  // 跳过工具条同步与溢出重排,layoutEpoch 不再被逐事件递增到缓存永远失效。
  let recognitionToolbarToken = "";
  const syncRecognitionToolbar = (): void => {
    const ocrActive = ocrModel?.active === true;
    const qrActive = qrModel?.active === true;
    const canCopyAll = ocrActive && (ocrModel?.document()?.spans.length ?? 0) > 0;
    const token = `${ocrActive}|${qrActive}|${canCopyAll}`;
    const toolbarChanged = token !== recognitionToolbarToken;
    recognitionToolbarToken = token;
    if (toolbarChanged) {
      ocrLayout.sync(ocrActive);
      ocrBtn.classList.toggle("active", ocrActive);
      qrBtn.classList.toggle("active", qrActive);
      markPressed(ocrBtn, ocrActive);
      markPressed(qrBtn, qrActive);
      // 取字一开始就占位。识别完成、按钮从无到有时，工具条不再被挤开一格。
      copyAllBtn.hidden = !ocrActive;
      copyAllBtn.classList.toggle("is-reserved", ocrActive && !canCopyAll);
      copyAllBtn.disabled = ocrActive && !canCopyAll;
      if (ocrActive && !canCopyAll) {
        copyAllBtn.setAttribute("aria-hidden", "true");
      } else {
        copyAllBtn.removeAttribute("aria-hidden");
      }
    }
    if (!ocrActive && !qrActive && (ocrWasActive || qrWasActive)) {
      editor?.setTool(editor.tool());
      if (recognitionNoticeActive) {
        recognitionNoticeActive = false;
        setNoteSource(copiedSource, copiedKind);
      }
    }
    ocrWasActive = ocrActive;
    qrWasActive = qrActive;
    if (toolbarChanged) {
      syncToolDataset();
    }
    redraw();
  };

  const syncWritebackUi = (): void => {
    updatePinBtn.hidden = writebackLabel === null;
    pinBtn.hidden = writebackLabel !== null;
  };

  // R7:「再来一次」只在长截图预览出现;功能关闭或普通截图时保持隐藏。
  const syncAgainUi = (): void => {
    againBtn.hidden = !longCaptureAgain;
  };

  let cropPlaceAttempts = 0;
  // 确认条默认贴画面下缘居中。与当前裁剪矩形相交时改到上缘，避免压住拖选范围。
  const placeCropBar = (): void => {
    if (!cropping) {
      return;
    }
    const frameRect = frameEl.getBoundingClientRect();
    const canvasRect = canvas.getBoundingClientRect();
    const barWidth = cropBar.offsetWidth;
    const barHeight = cropBar.offsetHeight;
    if (
      frameRect.width < 1 ||
      frameRect.height < 1 ||
      canvasRect.width < 1 ||
      canvasRect.height < 1 ||
      barWidth < 1 ||
      barHeight < 1
    ) {
      if (cropPlaceAttempts >= 2) {
        return;
      }
      cropPlaceAttempts += 1;
      requestAnimationFrame(() => {
        if (cropping) {
          placeCropBar();
        }
      });
      return;
    }
    cropPlaceAttempts = 0;
    const maxLeft = Math.max(0, frameRect.width - barWidth);
    const maxTop = Math.max(0, frameRect.height - barHeight);
    const left = Math.round(
      clamp(canvasRect.left - frameRect.left + (canvasRect.width - barWidth) / 2, 0, maxLeft),
    );
    const edgeTop = (preferred: number): number => Math.round(clamp(preferred, 0, maxTop));
    const bottomTop = edgeTop(canvasRect.bottom - frameRect.top - CROP_BAR_INSET - barHeight);
    const topTop = edgeTop(canvasRect.top - frameRect.top + CROP_BAR_INSET);
    const intersectsCrop = (top: number): boolean => {
      const rect = cropRect();
      if (!rect || canvas.width < 1 || canvas.height < 1) {
        return false;
      }
      const scaleX = canvasRect.width / canvas.width;
      const scaleY = canvasRect.height / canvas.height;
      const cropLeft = canvasRect.left + rect.x * scaleX;
      const cropTop = canvasRect.top + rect.y * scaleY;
      const cropRight = cropLeft + rect.width * scaleX;
      const cropBottom = cropTop + rect.height * scaleY;
      const barLeft = frameRect.left + left;
      const barTop = frameRect.top + top;
      return (
        barLeft < cropRight &&
        barLeft + barWidth > cropLeft &&
        barTop < cropBottom &&
        barTop + barHeight > cropTop
      );
    };
    const edge = intersectsCrop(bottomTop) ? "top" : "bottom";
    const top = edge === "top" ? topTop : bottomTop;
    const leftPx = `${left + frameEl.scrollLeft}px`;
    const topPx = `${top + frameEl.scrollTop}px`;
    if (
      cropBar.style.left !== leftPx ||
      cropBar.style.top !== topPx ||
      cropBar.style.transform !== "none" ||
      cropBar.dataset.cropEdge !== edge
    ) {
      cropBar.style.left = leftPx;
      cropBar.style.top = topPx;
      cropBar.style.right = "auto";
      cropBar.style.bottom = "auto";
      cropBar.style.transform = "none";
      cropBar.dataset.cropEdge = edge;
    }
  };

  const clearCropBarPlacement = (): void => {
    cropPlaceAttempts = 0;
    cropBar.style.left = "";
    cropBar.style.top = "";
    cropBar.style.right = "";
    cropBar.style.bottom = "";
    cropBar.style.transform = "";
    delete cropBar.dataset.cropEdge;
  };

  frameEl.addEventListener("scroll", placeCropBar);

  // 非「适应窗口」时按 zoomFactor 显示;1 即一个图像像素对一个物理像素。
  let actualSize = false;
  let zoomFactor = 1;
  let shownZoom = 1;
  let chromeLayoutKey = "";
  const syncDimensions = (): void => {
    const dimensions = root.querySelector("[data-preview-dimensions]");
    if (!(dimensions instanceof HTMLElement)) {
      return;
    }
    const text = frame
      ? t("preview.zoom.dimensions", { width: frame.width, height: frame.height })
      : "";
    dimensions.textContent = text;
    dimensions.removeAttribute("title");
    if (!text) {
      return;
    }
    requestAnimationFrame(() => {
      if (dimensions.textContent !== text) {
        return;
      }
      if (dimensions.scrollWidth > dimensions.clientWidth + 1) {
        dimensions.title = text;
      }
    });
  };
  const applyBeautifyChrome = (): void => {
    const pixelScale = 1 / Math.max(window.devicePixelRatio, 1);
    // clientWidth/clientHeight 会取整,在分数 DPI 下可能比实际空间大。
    // 使用不受滚动条显隐影响的精确边界,并向下对齐物理像素。
    const viewport = frameEl.getBoundingClientRect();
    const key = JSON.stringify([viewport.width, viewport.height, pixelScale, actualSize, zoomFactor,
      frame?.width, frame?.height, applyBeautify, beautifyOptions]);
    if (key === chromeLayoutKey) {
      placeCropBar();
      return;
    }
    chromeLayoutKey = key;
    syncDimensions();
    const availableWidth = Math.floor(viewport.width / pixelScale) * pixelScale;
    const availableHeight = Math.floor(viewport.height / pixelScale) * pixelScale;
    const displayScale = (width: number, height: number): number => {
      const scale = actualSize
        ? pixelScale * zoomFactor
        : Math.min(pixelScale, availableWidth / width, availableHeight / height);
      shownZoom = scale / pixelScale;
      zoomValueEl.textContent = frame ? `${Math.round(shownZoom * 100)}%` : "";
      return scale;
    };
    if (!applyBeautify || !frame) {
      root.dataset.beautify = "off";
      outputEl.removeAttribute("style");
      const scale = frame ? displayScale(frame.width, frame.height) : 1;
      canvas.style.width = frame ? `${frame.width * scale}px` : "";
      canvas.style.height = frame ? `${frame.height * scale}px` : "";
      canvas.style.borderRadius = "";
      canvas.style.boxShadow = "";
      placeCropBar();
      syncPanCursor();
      return;
    }
    const layout = beautifyLayout(frame.width, frame.height, beautifyOptions);
    const scale = displayScale(layout.outputWidth, layout.outputHeight);
    if (!Number.isFinite(scale) || scale <= 0) {
      placeCropBar();
      return;
    }
    root.dataset.beautify = "on";
    outputEl.style.boxSizing = "content-box";
    outputEl.style.width = `${frame.width * scale}px`;
    outputEl.style.height = `${frame.height * scale}px`;
    outputEl.style.padding = `${layout.origin * scale}px`;
    outputEl.style.background = beautifyBackground(beautifyOptions.preset);
    canvas.style.width = "100%";
    canvas.style.height = "100%";
    canvas.style.borderRadius = `${layout.radius * scale}px`;
    if (beautifyOptions.shadow && layout.shadowMargin > 0) {
      const blur = Math.max(1, layout.shadowMargin * 0.45) * scale;
      const offsetY = Math.max(1, layout.shadowMargin * 0.2) * scale;
      canvas.style.boxShadow = `0 ${offsetY}px ${blur}px ${resolveBeautifyShadowColor()}`;
    } else {
      canvas.style.boxShadow = "none";
    }
    placeCropBar();
    syncPanCursor();
  };

  onThemeChanged(() => {
    chromeLayoutKey = "";
    redraw();
  });

  const isFrameScrollable = (): boolean =>
    actualSize &&
    (frameEl.scrollWidth > frameEl.clientWidth + 1 || frameEl.scrollHeight > frameEl.clientHeight + 1);

  const syncPanCursor = (): void => {
    const canPan = isFrameScrollable();
    panHintEl.hidden = !canPan;
    root.classList.toggle("is-pan-ready", spacePanReady && canPan && panDrag === null);
    root.classList.toggle("is-panning", panDrag !== null);
  };

  const syncBeautifyBar = (): void => {
    beautifyToggleBtn.classList.toggle("active", applyBeautify);
    beautifyToggleBtn.setAttribute("aria-pressed", String(applyBeautify));
    beautifyToggleBtn.disabled = beautifySaving;
    quickBeautifyPresetsEl.hidden = !applyBeautify;
    quickBeautifyPresetsEl
      .querySelectorAll<HTMLButtonElement>("[data-quick-beautify-preset]")
      .forEach((button) => {
        const active = button.dataset.quickBeautifyPreset === beautifyOptions.preset;
        button.classList.toggle("active", active);
        button.setAttribute("aria-pressed", String(active));
        button.disabled = beautifySaving;
      });
  };

  const saveBeautifyQuick = async (
    nextApply: boolean,
    nextPreset: string = beautifyOptions.preset,
  ): Promise<void> => {
    if (beautifySaving) {
      return;
    }
    const prevApply = applyBeautify;
    const prevPreset = beautifyOptions.preset;
    applyBeautify = nextApply;
    beautifyOptions = { ...beautifyOptions, preset: nextPreset };
    beautifySaving = true;
    chromeLayoutKey = "";
    syncBeautifyBar();
    applyBeautifyChrome();
    try {
      await invoke("set_export_appearance", {
        appearance: {
          beautify: beautifyOptions,
          filenameTemplate: storedFilenameTemplate,
          applyBeautify,
          useFilenameTemplate: storedUseFilenameTemplate,
        },
      });
    } catch (error) {
      applyBeautify = prevApply;
      beautifyOptions = { ...beautifyOptions, preset: prevPreset };
      chromeLayoutKey = "";
      applyBeautifyChrome();
      setNote(invokeError(error, t("preview.error.action", { message: "" })), "error");
    } finally {
      beautifySaving = false;
      syncBeautifyBar();
    }
  };

  /** null 表示适应窗口。 */
  const setZoom = (next: number | null): void => {
    actualSize = next !== null;
    zoomFactor = next ?? 1;
    root.dataset.previewZoom = actualSize ? "actual" : "fit";
    if (!actualSize) {
      frameEl.scrollTo(0, 0);
    }
    root.querySelectorAll<HTMLButtonElement>("[data-preview-zoom]").forEach((option) => {
      const pressed = option.dataset.previewZoom === "actual" ? next === 1 : next === null;
      option.setAttribute("aria-pressed", String(pressed));
    });
    applyBeautifyChrome();
    syncPanCursor();
  };
  zoomValueEl.addEventListener("click", () => {
    setZoom(actualSize ? null : 1);
  });
  // 从当前实际倍率出发:适应窗口时放大一档,落在比当前倍率大的第一档上。
  const stepZoom = (direction: 1 | -1): void => {
    const next =
      direction > 0
        ? ZOOM_STEPS.find((step) => step > shownZoom + 0.001)
        : [...ZOOM_STEPS].reverse().find((step) => step < shownZoom - 0.001);
    if (next !== undefined) {
      setZoom(next);
    }
  };
  root.querySelectorAll<HTMLButtonElement>("[data-preview-zoom]").forEach((button) => {
    button.addEventListener("click", () => {
      setZoom(button.dataset.previewZoom === "actual" ? 1 : null);
    });
  });
  root.querySelectorAll<HTMLButtonElement>("[data-zoom-step]").forEach((button) => {
    button.addEventListener("click", () => {
      stepZoom(button.dataset.zoomStep === "1" ? 1 : -1);
    });
  });
  // Ctrl/⌘ + 滚轮:以指针处为锚点缩放,指针下的内容不跑开。
  frameEl.addEventListener(
    "wheel",
    (event) => {
      if (!(event.ctrlKey || event.metaKey) || !frame) {
        return;
      }
      event.preventDefault();
      const before = canvas.getBoundingClientRect();
      const ratioX = (event.clientX - before.left) / Math.max(before.width, 1);
      const ratioY = (event.clientY - before.top) / Math.max(before.height, 1);
      stepZoom(event.deltaY < 0 ? 1 : -1);
      const after = canvas.getBoundingClientRect();
      frameEl.scrollLeft += after.left + ratioX * after.width - event.clientX;
      frameEl.scrollTop += after.top + ratioY * after.height - event.clientY;
    },
    { passive: false },
  );

  // 工具轨和选项条会滚动,伪元素气泡会被裁掉。这两处共用一枚不受裁剪的气泡。
  const tipEl = document.createElement("div");
  tipEl.className = "preview-tip";
  tipEl.hidden = true;
  root.append(tipEl);
  let tipTimer = 0;
  const hideTip = (): void => {
    window.clearTimeout(tipTimer);
    tipEl.hidden = true;
  };
  const showTip = (target: HTMLElement, placement: "right" | "below"): void => {
    window.clearTimeout(tipTimer);
    tipTimer = window.setTimeout(() => {
      const text = target.dataset.tooltip;
      if (!text || !target.isConnected) {
        return;
      }
      tipEl.textContent = text;
      tipEl.hidden = false;
      const box = target.getBoundingClientRect();
      const tip = tipEl.getBoundingClientRect();
      const left = placement === "right" ? box.right + 8 : box.left + box.width / 2 - tip.width / 2;
      const top = placement === "right" ? box.top + box.height / 2 - tip.height / 2 : box.bottom + 6;
      tipEl.style.left = `${Math.round(clamp(left, 6, window.innerWidth - tip.width - 6))}px`;
      tipEl.style.top = `${Math.round(clamp(top, 6, window.innerHeight - tip.height - 6))}px`;
    }, 140);
  };
  const bindTips = (host: Element, placement: "right" | "below"): void => {
    const open = (event: Event): void => {
      const target = event.target instanceof Element ? event.target.closest("[data-tooltip]") : null;
      if (target instanceof HTMLElement) {
        showTip(target, placement);
      }
    };
    host.addEventListener("pointerover", open);
    host.addEventListener("focusin", open);
    host.addEventListener("pointerout", hideTip);
    host.addEventListener("focusout", hideTip);
    host.addEventListener("pointerdown", hideTip);
  };
  const railEl = root.querySelector<HTMLElement>(".preview-rail")!;
  bindTips(railEl, "right");
  bindTips(root.querySelector(".preview-context")!, "below");
  const syncRailEdges = (): void => {
    railEl.classList.toggle("can-scroll-up", railEl.scrollTop > 1);
    railEl.classList.toggle(
      "can-scroll-down",
      railEl.scrollTop + railEl.clientHeight < railEl.scrollHeight - 1,
    );
  };
  railEl.addEventListener("scroll", syncRailEdges, { passive: true });
  new ResizeObserver(syncRailEdges).observe(railEl);

  // 「保存 · 中」比「保存 · 高」宽。先按最宽的质量档留宽，切换时工具条不再被撑开。
  const reserveSaveWidth = (): void => {
    const saveBtn = root.querySelector<HTMLButtonElement>("[data-action=save]");
    const parent = saveBtn?.parentElement ?? null;
    if (!saveBtn || !parent || saveBtn.getClientRects().length === 0) {
      return;
    }
    const probe = saveBtn.cloneNode(true);
    if (!(probe instanceof HTMLButtonElement)) {
      return;
    }
    const probeLabel = probe.querySelector("span");
    if (!probeLabel) {
      return;
    }
    probe.style.position = "absolute";
    probe.style.visibility = "hidden";
    probe.style.pointerEvents = "none";
    probe.style.minWidth = "0";
    probe.style.width = "auto";
    probe.style.whiteSpace = "nowrap";
    parent.append(probe);
    let widest = 0;
    for (const item of SAVE_QUALITIES) {
      probeLabel.textContent = t("preview.action.save_with_quality", {
        quality: t(item.labelKey),
      });
      widest = Math.max(widest, probe.getBoundingClientRect().width);
    }
    probe.remove();
    if (widest <= 0) {
      return;
    }
    const next = `${Math.ceil(widest)}px`;
    if (saveBtn.style.minWidth !== next) {
      saveBtn.style.minWidth = next;
    }
  };

  const syncSaveQuality = (): void => {
    const option = SAVE_QUALITIES.find((item) => item.value === saveQuality);
    saveQualityRoot.querySelectorAll<HTMLButtonElement>("[data-save-quality]").forEach((button) => {
      const selected = button.dataset.saveQuality === saveQuality;
      button.classList.toggle("active", selected);
      button.setAttribute("aria-checked", String(selected));
    });
    const saveLabel = root.querySelector("[data-action=save] span");
    if (saveLabel && option) {
      saveLabel.textContent = t("preview.action.save_with_quality", { quality: t(option.labelKey) });
    }
    if (saveQualityToggle instanceof HTMLButtonElement && option) {
      const tip = t("preview.quality.current", { quality: t(option.titleKey) });
      saveQualityToggle.dataset.tooltip = tip;
      saveQualityToggle.setAttribute("aria-label", tip);
    }
    reserveSaveWidth();
  };

  const toggleQualityPanel = (open?: boolean, restoreFocus = false): void => {
    const next = open ?? saveQualityPanel.hidden;
    const panelHadFocus = saveQualityPanel.contains(document.activeElement);
    if (next) {
      // 重开先回 CSS 锚点(右锚)再钳制,与更多/样式面板同一套边界语义。
      saveQualityPanel.style.left = "";
      saveQualityPanel.style.right = "";
      saveQualityPanel.style.top = "";
      saveQualityPanel.style.bottom = "";
    }
    saveQualityPanel.hidden = !next;
    saveQualityToggle.classList.toggle("active", next);
    saveQualityToggle.setAttribute("aria-expanded", next ? "true" : "false");
    if (next) {
      clampFloatingPanel(saveQualityPanel);
      const current = saveQualityPanel.querySelector<HTMLButtonElement>(
        `[data-save-quality="${saveQuality}"]`,
      );
      current?.focus();
    } else if (restoreFocus || panelHadFocus) {
      saveQualityToggle.focus();
    }
  };

  // 质量面板属于 preview 宿主且位于标注层之上。捕获阶段优先消费 Esc，
  // 避免标注编辑器先清选中/取消文字编辑后阻止宿主关闭当前顶层面板。
  window.addEventListener(
    "keydown",
    (event) => {
      if (
        event.key !== "Escape" ||
        event.isComposing ||
        event.keyCode === 229 ||
        saveQualityPanel.hidden
      ) {
        return;
      }
      event.preventDefault();
      event.stopImmediatePropagation();
      toggleQualityPanel(false, true);
    },
    { capture: true },
  );

  // menuitemradio 的键盘契约:方向键/Home/End 在质量项间移动并选中
  // (选中走既有 click 委托,持久化路径不变);Esc 关闭由上面的捕获监听处理。
  saveQualityPanel.addEventListener("keydown", (event) => {
    handleRadioGroupKeydown(event, saveQualityPanel, "[data-save-quality]");
  });

  editor = mountAnnotationEditor({
    root,
    canvas,
    ctx,
    toolbar: toolbarEl,
    textHost: frameEl,
    styleDock: styleDockEl,
    // 撤销/重做/删除是对画面内容的操作,和工具选项同排,放在右端。
    actionsDock: historyDockEl,
    inlineTools: true,
    enabledTools: [],
    frame: () => frame,
    redraw,
    // R2/R4/R6:取字、二维码、裁剪与空格拖移任一激活时画布输入不进入标注。
    isEditable: () =>
      !busy &&
      !loading &&
      source !== null &&
      !cropping &&
      !spacePanReady &&
      panDrag === null &&
      ocrModel?.active !== true &&
      qrModel?.active !== true,
    onToolHint: (hint) => {
      if (hint) {
        setNoteKey(hint.key, hint.params);
      } else if (!note.classList.contains("is-error")) {
        setNoteSource(copiedSource, copiedKind);
      }
    },
    onToolChange: () => {
      // 手动切回标注工具即退出取字/二维码识别,结束识别后恢复标注/复制/保存路径。
      ocrModel?.deactivate();
      qrModel?.deactivate();
      // 单键切到轨外的工具时,让它滚进视野。
      toolbarEl.querySelector(".active")?.scrollIntoView({ block: "nearest" });
    },
    // 样式持久化失败等:沿用既有提示条错误呈现,不静默丢失。
    onError: (error) => {
      if (typeof error === "string") {
        setNote(error, "error");
      } else {
        setNoteKey(error.key, error.params, "error");
      }
    },
    // R6:标注栈为空时把 Ctrl+Z/Y 与工具条撤销/重做交给预览变换快照。
    // 新标注编辑使变换重做分支失效(与编辑器 pushAction 清 redo 同一语义):
    // 编辑器仍有未撤销编辑时,不再提供变换重做。
    onUndoFallback: () => (cropping ? false : undoTransform()),
    onRedoFallback: () => (cropping ? false : redoTransform()),
    canUndoFallback: () => !cropping && transformUndo,
    canRedoFallback: () => !cropping && transformRedo && !(editor?.canUndo() ?? false),
  });

  // R2:共享取字模型(结果面板 + 图上三态 + 显式复制)。面板挂在预览舞台,
  // 与标注编辑器的 isEditable 互斥:取字期间画布输入只给取字。
  ocrModel = mountOcrModel({
    host: stageEl,
    notice: (message, kind) => {
      recognitionNoticeActive = true;
      if (kind === "success") {
        setNote(message, "success");
      } else if (kind === "error") {
        setNote(message, "error");
      } else if (kind === "empty") {
        setNote(message, "plain");
      } else {
        setNote(message);
      }
    },
    onChange: syncRecognitionToolbar,
  });

  // R4:共享二维码识别模型(结果面板 + 显式复制)。与取字互斥激活:
  // 识别只读预览帧,内容展示后由用户点复制写入剪贴板,不自动打开链接。
  qrModel = mountQrModel({
    host: stageEl,
    notice: (message, kind) => {
      recognitionNoticeActive = true;
      if (kind === "success") {
        setNote(message, "success");
      } else if (kind === "error") {
        setNote(message, "error");
      } else if (kind === "empty") {
        setNote(message, "plain");
      } else {
        setNote(message);
      }
    },
    onChange: syncRecognitionToolbar,
  });

  let regionToolsTicket = 0;
  const applyRegionTools = (tools: RegionTools): void => {
    const enabled = REGION_TOOL_FIELDS.flatMap((field) =>
      tools[field.id] && isAnnotationTool(field.id) ? [field.id] : [],
    );
    enabledAnnotation = new Set(enabled);
    editor?.setEnabledTools(enabled);
    ocrBtn.hidden = tools.ocr !== true;
    qrBtn.hidden = tools.qr !== true;
    if (tools.ocr !== true) {
      ocrModel?.deactivate();
    }
    if (tools.qr !== true) {
      qrModel?.deactivate();
    }
  };
  const loadRegionTools = (): void => {
    const ticket = ++regionToolsTicket;
    editor?.setEnabledTools([]);
    enabledAnnotation = new Set();
    ocrBtn.hidden = true;
    qrBtn.hidden = true;
    void invoke<{ regionTools?: RegionTools }>("get_ui_settings")
      .then((settings) => {
        if (ticket !== regionToolsTicket) {
          return;
        }
        applyRegionTools(settings.regionTools ?? PREVIEW_TOOL_DEFAULTS);
      })
      .catch(() => {
        if (ticket !== regionToolsTicket) {
          return;
        }
        applyRegionTools(PREVIEW_TOOL_DEFAULTS);
      });
  };
  new ResizeObserver(() => {
    if (!saveQualityPanel.hidden) clampFloatingPanel(saveQualityPanel);
  }).observe(root);
  loadRegionTools();

  const activateOcr = (): void => {
    if (busy || loading || ocrBtn.hidden || ocrModel?.active) {
      return;
    }
    qrModel?.deactivate();
    editor?.commitText();
    editor?.deactivateTool();
    editor?.clearSelection();
    editor?.dismissChrome();
    ocrModel?.activate();
  };

  const activateQr = (): void => {
    if (busy || loading || qrBtn.hidden || qrModel?.active) {
      return;
    }
    ocrModel?.deactivate();
    editor?.commitText();
    editor?.deactivateTool();
    editor?.clearSelection();
    editor?.dismissChrome();
    qrModel?.activate();
  };

  // R2:禁用原因复用共享 data-tooltip 气泡(与设置页同惯例):hover/聚焦
  // 可读到当前语言的原因词条;启用时恢复共享 i18n 机制维护的动作提示
  // (applyTranslations 会向同一 dataset.tooltip 写 data-i18n-title 词条),
  // 无动作提示的按钮才移除属性,不残留空气泡。
  const setDisabledReason = (
    button: HTMLButtonElement,
    reason: CatalogKey | null,
    params?: Record<string, string | number>,
  ): void => {
    const parent = button.parentElement;
    const host =
      parent instanceof HTMLElement && parent.classList.contains("preview-crop-confirm-wrap")
        ? parent
        : button;
    if (reason === null) {
      const titleKey = button.dataset.i18nTitle as CatalogKey | undefined;
      if (host !== button) {
        delete host.dataset.tooltip;
      }
      if (titleKey) {
        button.dataset.tooltip = t(titleKey);
      } else {
        delete button.dataset.tooltip;
      }
    } else if (host !== button) {
      // 禁用按钮收不到悬停。原因挂在外层，指针落在置灰的确认上也能读到。
      delete button.dataset.tooltip;
      host.dataset.tooltip = t(reason, params);
    } else {
      button.dataset.tooltip = t(reason, params);
    }
  };

  // 裁剪互斥的可见状态:进入裁剪时禁用工具条其余按钮并只记录本批节点,
  // 退出时恢复这些;其他原因(忙碌/录制/编辑器撤销态)维护的禁用不被覆盖。
  let cropLockedButtons: HTMLButtonElement[] = [];

  // 裁剪模式的界面状态:松开仅暂存选区,确认按钮/Enter 提交,处理期间禁止重复操作。
  // 拖选全程同步尺寸徽标;确认按钮按最小边长诚实置灰,不足时悬停可读原因。
  // 拖过最小边长时说明从操作提示换成「至少 N 像素」。两句长短不同，确认条会
  // 变宽变高，按钮在光标底下挪开。按更宽的那句留宽，再按当前实际宽度留高。
  const cropHintWidthByLang = new Map<string, number>();
  const cropHintHeightByBox = new Map<string, number>();
  let cropHintStageWidth = -1;
  const reserveCropHint = (): void => {
    if (cropHintEl.getClientRects().length === 0) {
      return;
    }
    const lang = currentLanguage();
    const stageWidth = stageEl.clientWidth;
    if (
      cropHintWidthByLang.has(lang) &&
      cropHintStageWidth === stageWidth &&
      cropHintEl.style.minWidth !== "" &&
      cropHintEl.style.minHeight !== ""
    ) {
      return;
    }
    cropHintStageWidth = stageWidth;
    let widthPx = cropHintWidthByLang.get(lang);
    if (widthPx === undefined) {
      const probe = document.createElement("span");
      probe.className = "preview-crop-hint";
      probe.style.position = "absolute";
      probe.style.visibility = "hidden";
      probe.style.pointerEvents = "none";
      probe.style.width = "max-content";
      probe.style.maxWidth = "none";
      probe.style.minWidth = "0";
      probe.style.height = "auto";
      probe.style.minHeight = "0";
      probe.style.whiteSpace = "nowrap";
      root.append(probe);
      const texts: Array<{ text: string; bold: boolean }> = [
        { text: t("preview.crop.hint"), bold: false },
        { text: t("preview.crop.too_small", { detail: MIN_CROP_EDGE }), bold: true },
      ];
      let widest = 0;
      for (const item of texts) {
        probe.classList.toggle("is-too-small", item.bold);
        probe.textContent = item.text;
        widest = Math.max(widest, probe.getBoundingClientRect().width);
      }
      probe.remove();
      const maxWidth = Number.parseFloat(getComputedStyle(cropHintEl).maxWidth);
      const capped = Number.isFinite(maxWidth) && maxWidth > 0 ? Math.min(widest, maxWidth) : widest;
      widthPx = Math.ceil(capped);
      if (widthPx <= 0) {
        return;
      }
      cropHintWidthByLang.set(lang, widthPx);
    }
    cropHintEl.style.minWidth = `min(${widthPx}px, 100%)`;
    const boxWidth = cropHintEl.clientWidth;
    if (boxWidth <= 0) {
      return;
    }
    const heightKey = `${lang}:${boxWidth}`;
    let heightPx = cropHintHeightByBox.get(heightKey);
    if (heightPx === undefined) {
      const probe = document.createElement("span");
      probe.className = "preview-crop-hint";
      probe.style.position = "absolute";
      probe.style.visibility = "hidden";
      probe.style.pointerEvents = "none";
      probe.style.width = `${boxWidth}px`;
      probe.style.maxWidth = "none";
      probe.style.minWidth = "0";
      probe.style.height = "auto";
      probe.style.minHeight = "0";
      probe.style.whiteSpace = "normal";
      root.append(probe);
      const texts: Array<{ text: string; bold: boolean }> = [
        { text: t("preview.crop.hint"), bold: false },
        { text: t("preview.crop.too_small", { detail: MIN_CROP_EDGE }), bold: true },
      ];
      let tallest = 0;
      for (const item of texts) {
        probe.classList.toggle("is-too-small", item.bold);
        probe.textContent = item.text;
        tallest = Math.max(tallest, probe.getBoundingClientRect().height);
      }
      probe.remove();
      heightPx = Math.ceil(tallest);
      if (heightPx <= 0) {
        return;
      }
      cropHintHeightByBox.set(heightKey, heightPx);
    }
    cropHintEl.style.minHeight = `${heightPx}px`;
  };

  // 拖选时尺寸从「8 × 8」涨到整图。位数变多会把确认和取消往旁边顶。
  // 整图尺寸是这次裁剪的上限，按它留宽，拖的过程中按钮不再跟着数字挪。
  const cropSizeWidthCache = new Map<string, number>();
  const reserveCropSize = (): void => {
    if (canvas.width <= 0 || canvas.height <= 0 || cropSizeEl.getClientRects().length === 0) {
      return;
    }
    const key = `${currentLanguage()}:${canvas.width}x${canvas.height}`;
    let widthPx = cropSizeWidthCache.get(key);
    if (widthPx === undefined) {
      const probe = document.createElement("span");
      probe.className = "preview-crop-size";
      probe.style.position = "absolute";
      probe.style.visibility = "hidden";
      probe.style.pointerEvents = "none";
      probe.style.width = "max-content";
      probe.style.maxWidth = "none";
      probe.style.minWidth = "0";
      probe.style.whiteSpace = "nowrap";
      probe.textContent = t("preview.zoom.dimensions", {
        width: canvas.width,
        height: canvas.height,
      });
      root.append(probe);
      widthPx = Math.ceil(probe.getBoundingClientRect().width);
      probe.remove();
      if (widthPx <= 0) {
        return;
      }
      cropSizeWidthCache.set(key, widthPx);
    }
    const next = `min(${widthPx}px, 100%)`;
    if (cropSizeEl.style.minWidth !== next) {
      cropSizeEl.style.minWidth = next;
    }
  };

  const syncCropUi = (): void => {
    cropBar.hidden = !cropping;
    cropBtn.classList.toggle("active", cropping);
    markPressed(cropBtn, cropping);
    // 裁剪中不要真正 disabled：禁用按钮收不到悬停，转不动的原因就出不来。
    // 和工具条上其它按钮一样，用后面的 aria-disabled 拦住点击并挂上说明。
    rotateLeftBtn.disabled = busy;
    rotateRightBtn.disabled = busy;
    cropBtn.disabled = busy;
    // 录制内容不能旋转/裁剪。用 aria-disabled 而不是 disabled：禁用按钮收不到悬停，
    // 原因提示要能出现在工具条和溢出菜单里。
    const recordingLocked = recordingContent && !cropping;
    for (const button of [rotateLeftBtn, rotateRightBtn, cropBtn]) {
      if (recordingLocked && !button.disabled) {
        button.setAttribute("aria-disabled", "true");
      } else if (!cropLockedButtons.includes(button)) {
        button.removeAttribute("aria-disabled");
      }
    }
    // 裁剪与关闭保持可用;裁剪确认条不在工具条内,自身按钮不受影响。
    // 溢出菜单里的按钮是同一批节点移动,同样命中。根级 click 守卫仍兜底。
    const mutexButtons = root.querySelectorAll<HTMLButtonElement>(
      '.preview-toolbar button:not([data-action="crop"]):not([data-action="close"])',
    );
    const restoreToolbarTip = (button: HTMLButtonElement): void => {
      const titleKey = button.dataset.i18nTitle as CatalogKey | undefined;
      if (titleKey) {
        button.dataset.tooltip = t(titleKey);
      } else {
        delete button.dataset.tooltip;
      }
      button.removeAttribute("title");
    };
    const showCropLock = (button: HTMLButtonElement): void => {
      const reason = t("preview.crop.toolbar_locked");
      button.dataset.cropLock = "true";
      button.setAttribute("aria-disabled", "true");
      button.dataset.tooltip = reason;
      button.removeAttribute("title");
    };
    if (cropping) {
      mutexButtons.forEach((button) => {
        if (button.disabled || cropLockedButtons.includes(button)) {
          return;
        }
        cropLockedButtons.push(button);
      });
    } else if (cropLockedButtons.length > 0) {
      for (const button of cropLockedButtons) {
        delete button.dataset.cropLock;
        button.removeAttribute("aria-disabled");
        restoreToolbarTip(button);
      }
      cropLockedButtons = [];
    }
    const rect = cropRect();
    const cropReady =
      rect !== null && rect.width >= MIN_CROP_EDGE && rect.height >= MIN_CROP_EDGE;
    const cropSizeText =
      rect === null ? "" : t("preview.zoom.dimensions", { width: rect.width, height: rect.height });
    cropSizeEl.textContent = cropSizeText;
    cropSizeEl.removeAttribute("title");
    if (cropSizeText) {
      requestAnimationFrame(() => {
        if (cropSizeEl.textContent !== cropSizeText) {
          return;
        }
        if (cropSizeEl.scrollWidth > cropSizeEl.clientWidth + 1) {
          cropSizeEl.title = cropSizeText;
        }
      });
    }
    const tooSmall = rect !== null && !cropReady;
    cropSizeEl.classList.toggle("is-too-small", tooSmall);
    cropHintEl.classList.toggle("is-too-small", tooSmall);
    if (tooSmall) {
      cropHintEl.dataset.i18n = "preview.crop.too_small";
      cropHintEl.dataset.i18nParams = JSON.stringify({ detail: MIN_CROP_EDGE });
      cropHintEl.textContent = t("preview.crop.too_small", { detail: MIN_CROP_EDGE });
    } else if (cropHintEl.dataset.i18n !== "preview.crop.hint") {
      delete cropHintEl.dataset.i18nParams;
      cropHintEl.dataset.i18n = "preview.crop.hint";
      cropHintEl.textContent = t("preview.crop.hint");
    }
    cropConfirmBtn.disabled = busy || !cropReady;
    setDisabledReason(
      cropConfirmBtn,
      busy
        ? "preview.crop.disabled_busy"
        : cropReady
          ? null
          : rect === null
            ? "preview.crop.disabled_no_selection"
            : "error.preview.crop_too_small",
      rect !== null && !cropReady ? { detail: MIN_CROP_EDGE } : undefined,
    );
    cropCancelBtn.disabled = busy;
    setDisabledReason(cropCancelBtn, busy ? "preview.crop.disabled_busy" : null);
    // 录制内容不支持旋转/裁剪。裁剪中的其它按钮在后面单独写原因。
    const transformReason: CatalogKey | null = recordingContent
      ? "preview.action.recording_disabled"
      : null;
    setDisabledReason(rotateLeftBtn, transformReason);
    setDisabledReason(rotateRightBtn, transformReason);
    setDisabledReason(cropBtn, transformReason);
    // 裁剪中其它工具保持可悬停，原因写在按钮上。真正 disabled 时提示不会出现。
    for (const button of cropLockedButtons) {
      showCropLock(button);
    }
    if (cropping) {
      reserveCropHint();
      reserveCropSize();
      placeCropBar();
    } else {
      clearCropBarPlacement();
    }
    syncToolDataset();
  };

  // 拖选期间的裁剪条同步按帧合并:选区端点仍逐事件更新(松开取值准确),
  // 工具条/裁剪条的 DOM 写与几何读(getBoundingClientRect/offsetWidth)每帧
  // 至多一次,不再以鼠标事件频率写后读强制布局。
  let cropUiFrame = 0;
  const scheduleCropUi = (): void => {
    if (cropUiFrame) {
      return;
    }
    cropUiFrame = requestAnimationFrame(() => {
      cropUiFrame = 0;
      syncCropUi();
    });
  };

  const syncActivity = (): void => {
    const active = busy || loading;
    root.setAttribute("aria-busy", String(active));
    root.classList.toggle("is-loading", loading);
    root.classList.toggle("is-working", busy);
    // 画面没载入时工具条仍是 inert，但外观和正常工具条一样。标成不可用，避免点了没反应。
    root.classList.toggle("is-unavailable", source === null && !loading);
    root.querySelectorAll<HTMLElement>("[data-preview-toolbar]").forEach((toolbar) => {
      toolbar.inert = active || !source;
    });
    note.classList.toggle("is-progress", active);
    syncCropUi();
  };
  const setBusy = (value: boolean): void => {
    busy = value;
    syncActivity();
  };

  const exitCrop = (): void => {
    if (!cropping || busy) {
      return;
    }
    cropping = false;
    cropDragging = false;
    cropStart = null;
    cropCurrent = null;
    // 先恢复工具条互斥禁用,再让编辑器重算撤销/重做/删除按钮态;
    // 顺序反了,编辑器刚同步的禁用态会被解锁覆盖。
    syncCropUi();
    // 恢复标注工具条高亮(enterCrop 为进入裁剪清掉了)。
    editor?.setTool(editor.tool());
    setNoteSource(copiedSource, copiedKind);
    redraw();
  };

  const enterCrop = (): void => {
    if (cropping || !frame || busy || recordingContent) {
      return;
    }
    cropping = true;
    cropDragging = false;
    cropStart = null;
    cropCurrent = null;
    ocrModel?.deactivate();
    qrModel?.deactivate();
    editor?.commitText();
    editor?.deactivateTool();
    editor?.clearSelection();
    editor?.dismissChrome();
    syncCropUi();
    setNoteKey("preview.crop.hint");
    redraw();
  };

  const copyBtn = root.querySelector<HTMLButtonElement>("[data-action=copy]");
  let copyReset = 0;
  const setCopyIcon = (copied: boolean): void => {
    if (!(copyBtn instanceof HTMLButtonElement)) {
      return;
    }
    const icon = copyBtn.querySelector("svg");
    if (icon) {
      icon.outerHTML = copied ? icons.check : icons.copy;
    }
  };
  // 「复制」和「已复制」宽度不同。先按更宽的那句留出位置，成功时工具条不再被撑开。
  const reserveCopyWidth = (): void => {
    if (!(copyBtn instanceof HTMLButtonElement) || !copyBtn.isConnected) {
      return;
    }
    const parent = copyBtn.parentElement;
    const probe = copyBtn.cloneNode(true);
    if (!parent || !(probe instanceof HTMLButtonElement)) {
      return;
    }
    const probeLabel = probe.querySelector("span");
    if (!probeLabel) {
      return;
    }
    probe.style.position = "absolute";
    probe.style.visibility = "hidden";
    probe.style.pointerEvents = "none";
    probe.style.minWidth = "0";
    probe.style.width = "auto";
    parent.append(probe);
    let widest = 0;
    for (const text of [t("preview.action.copy"), t("preview.action.copied")]) {
      probeLabel.textContent = text;
      widest = Math.max(widest, probe.getBoundingClientRect().width);
    }
    probe.remove();
    if (widest > 0) {
      copyBtn.style.minWidth = `${Math.ceil(widest)}px`;
    }
  };

  const flashCopiedButton = (): void => {
    if (!(copyBtn instanceof HTMLButtonElement)) {
      return;
    }
    reserveCopyWidth();
    copyBtn.classList.add("is-copied");
    const label = copyBtn.querySelector("span");
    if (label) {
      label.textContent = t("preview.action.copied");
    }
    copyBtn.dataset.tooltip = t("preview.action.copied");
    setCopyIcon(true);
    window.clearTimeout(copyReset);
    copyReset = window.setTimeout(() => {
      copyBtn.classList.remove("is-copied");
      setCopyIcon(false);
      applyTranslations(copyBtn);
    }, BUTTON_FLASH_MS);
  };

  const pulseNote = (): void => {
    note.classList.remove("is-pulse");
    void note.offsetWidth;
    note.classList.add("is-pulse");
  };

  const copy = async (): Promise<void> => {
    if (!source) return;
    if (busy || loading) {
      pulseNote();
      return;
    }
    editor?.commitText();
    setBusy(true);
    setNoteKey("preview.note.copying");
    try {
      const annotations = editor?.exportList() ?? [];
      await invoke("copy_preview_png", { annotations });
      setCopied(
        annotations.length > 0
          ? { key: "preview.copied_annotated", text: "" }
          : { key: "preview.copied_clean", text: "" },
        "success",
      );
      flashCopiedButton();
      pulseNote();
    } catch (error) {
      setNote(invokeError(error, t("preview.error.copy_fallback")), "error");
    } finally {
      setBusy(false);
    }
  };

  const save = async (): Promise<void> => {
    if (!source) return;
    if (busy || loading) {
      pulseNote();
      return;
    }
    editor?.commitText();
    setBusy(true);
    // 进行中提示不自动消失:由成功/取消/失败文案替换(ADR-2)。
    setNoteKey("preview.note.saving");
    try {
      const result = await invoke<{
        saved: boolean;
        format?: ExportFormat;
        path?: string | null;
      }>("save_preview_png", {
        annotations: editor?.exportList() ?? [],
        quality: saveQuality,
      });
      if (result.saved) {
        const format = result.format ?? "png";
        const name = fileNameFromPath(result.path) ?? `cropmark.${format === "jpeg" ? "jpg" : format}`;
        setNoteKey("preview.note.saved", { name }, "success");
      } else {
        // 保存对话框取消(saved=false)不是错误,也不是下一步用法说明。正文色，和成功、失败分开。
        setNoteKey("preview.note.save_canceled", undefined, "plain");
      }
    } catch (error) {
      setNote(invokeError(error, t("preview.error.save_fallback")), "error");
    } finally {
      setBusy(false);
    }
  };

  // 贴图:当前标注合成图钉成置顶小窗;预览保持打开,可继续标注/再贴。
  // R7:一键重新进入长截图选区;不记忆选区坐标,后端按当前会话模式与
  // 功能开关守卫,拒绝时回本地化错误而不是静默。
  const captureAgain = async (): Promise<void> => {
    if (busy || loading) {
      return;
    }
    setBusy(true);
    const generation = previewLoad;
    try {
      await invoke("capture_again_long");
      // 受理成功后隐藏前置已把预览窗收起(不再可见):同步释放驻留位图,
      // 与贴图回写/关闭预览同一条策略;被拒绝时窗口仍在,不释放。
      if (generation === previewLoad) {
        releasePreviewMemory();
      }
    } catch (error) {
      setNote(invokeError(error, t("preview.error.again_fallback")), "error");
    } finally {
      // dispatch 为 fire-and-forget:受理后由隐藏前置把预览窗收起;
      // 被拒绝(会话占用/功能关闭)时恢复交互让提示条错误可见。
      setBusy(false);
    }
  };

  const pin = async (): Promise<void> => {
    if (busy || loading || cropping) {
      if (busy || loading) {
        pulseNote();
      }
      return;
    }
    editor?.commitText();
    setBusy(true);
    setNoteKey("preview.note.pinning");
    try {
      await invoke("pin_current", { annotations: editor?.exportList() ?? [] });
      setNoteKey("preview.note.pinned", undefined, "success");
    } catch (error) {
      setNote(invokeError(error, t("preview.error.pin_fallback")), "error");
    } finally {
      setBusy(false);
    }
  };

  // 再标注确认:把当前标注写回来源贴图,Rust 更新源图并通知贴图窗换图;
  // 成功后预览由 Rust 关闭。取消(直接关闭预览)不改动贴图内容。
  const updatePin = async (): Promise<void> => {
    if (busy || loading || cropping || writebackLabel === null) {
      return;
    }
    editor?.commitText();
    setBusy(true);
    setNoteKey("preview.note.updating_pin");
    try {
      const generation = previewLoad;
      await invoke("update_pin_from_preview", { annotations: editor?.exportList() ?? [] });
      // 成功后 Rust 已隐藏预览窗(复用不销毁):同步释放驻留位图。
      if (generation === previewLoad) {
        releasePreviewMemory();
      }
    } catch (error) {
      setNote(invokeError(error, t("preview.error.update_pin_fallback")), "error");
    } finally {
      setBusy(false);
    }
  };

  /// 预览关闭(后端已隐藏复用窗口)后释放源画布与显示画布的后备存储,
  /// 避免托盘常驻的隐藏 WebView 按整幅截图分辨率驻留;下一次 loadPreview
  /// 全量复位并按新帧重设画布尺寸。
  const releasePreviewMemory = (): void => {
    source = null;
    frame = null;
    if (canvas.width !== 0 || canvas.height !== 0) {
      canvas.width = 0;
      canvas.height = 0;
    }
  };

  const closePreview = (): void => {
    const generation = previewLoad;
    void invoke("close_preview")
      .then(() => {
        if (generation === previewLoad) {
          releasePreviewMemory();
        }
      })
      .catch((error) => {
        setNote(invokeError(error, t("preview.error.close_fallback")), "error");
      });
  };

  // 放大态手抓拖移:Space + 左键 或 中键拖移视口,不必去瞄准滚动条。
  frameEl.addEventListener(
    "mousedown",
    (event) => {
      if (!isFrameScrollable()) {
        return;
      }
      const middlePan = event.button === 1;
      const spacePan = event.button === 0 && spacePanReady;
      if (!middlePan && !spacePan) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      panDrag = {
        startX: event.clientX,
        startY: event.clientY,
        scrollLeft: frameEl.scrollLeft,
        scrollTop: frameEl.scrollTop,
      };
      syncPanCursor();
    },
    { capture: true },
  );

  // 裁剪拖选优先;取字/二维码识别期间交给共享模型,画布不接受标注输入。
  canvas.addEventListener("mousedown", (event) => {
    if (event.button !== 0 || !frame || busy || spacePanReady || panDrag !== null) {
      return;
    }
    if (cropping) {
      event.preventDefault();
      cropDragging = true;
      cropStart = physicalPoint(event);
      cropCurrent = cropStart;
      syncCropUi();
      redraw();
      return;
    }
    if (ocrModel?.active !== true) {
      return;
    }
    event.preventDefault();
    ocrModel.pointerDown(physicalPoint(event));
  });

  // 取字用右键:共享标注层不接管取字工具,这里兜底阻止浏览器菜单。
  canvas.addEventListener("contextmenu", (event) => {
    event.preventDefault();
  });

  window.addEventListener("mousemove", (event) => {
    if (panDrag !== null) {
      frameEl.scrollLeft = panDrag.scrollLeft - (event.clientX - panDrag.startX);
      frameEl.scrollTop = panDrag.scrollTop - (event.clientY - panDrag.startY);
      return;
    }
    if (cropping) {
      if (!cropDragging || !cropStart || busy) {
        return;
      }
      cropCurrent = physicalPoint(event);
      scheduleCropUi();
      redraw();
      return;
    }
    if (ocrModel?.active !== true) {
      return;
    }
    ocrModel.pointerMove(physicalPoint(event));
  });

  window.addEventListener("mouseup", (event) => {
    if (panDrag !== null) {
      panDrag = null;
      syncPanCursor();
      return;
    }
    if (cropping) {
      if (event.button !== 0 || !cropDragging || busy) {
        return;
      }
      // 松开只暂存选区:确认按钮/Enter 才提交,误拖可重新拖选或取消。
      cropDragging = false;
      cropCurrent = physicalPoint(event);
      syncCropUi();
      redraw();
      return;
    }
    if (ocrModel?.active !== true) {
      return;
    }
    ocrModel.pointerUp();
  });

  window.addEventListener("blur", () => {
    // 在窗口外松开或切换应用后,普通鼠标移动不得继续改变选框或保持拖移态。
    cropDragging = false;
    spacePanReady = false;
    panDrag = null;
    syncPanCursor();
  });

  window.addEventListener("keyup", (event) => {
    if (event.code === "Space" && spacePanReady) {
      spacePanReady = false;
      syncPanCursor();
    }
  });

  cropBar.addEventListener("click", (event) => {
    const button = event.target instanceof Element ? event.target.closest("[data-crop-action]") : null;
    if (!(button instanceof HTMLButtonElement) || button.disabled) {
      return;
    }
    if (button.dataset.cropAction === "cancel") {
      exitCrop();
    } else if (button.dataset.cropAction === "confirm") {
      void confirmCrop();
    }
  });

  root.addEventListener("click", (event) => {
    const button = event.target instanceof Element ? event.target.closest("button") : null;
    if (!(button instanceof HTMLButtonElement) || button.getAttribute("aria-disabled") === "true") {
      return;
    }
    if (button.dataset.action === "retry-preview") {
      loadPreview();
      return;
    }
    // 裁剪中只受理裁剪条与关闭:其余动作先退出裁剪再执行会丢失当前选区语义。
    if (cropping && button.dataset.action !== "crop" && button.dataset.action !== "close") {
      return;
    }
    if (button.dataset.tool === "ocr") {
      activateOcr();
      return;
    }
    if (button.dataset.tool === "qr") {
      activateQr();
      return;
    }
    if (button.dataset.action === "rotate-left") {
      void rotate("left");
      return;
    }
    if (button.dataset.action === "rotate-right") {
      void rotate("right");
      return;
    }
    if (button.dataset.action === "crop") {
      if (cropping) {
        exitCrop();
      } else {
        enterCrop();
      }
      return;
    }
    const nextQuality = button.dataset.saveQuality;
    if (nextQuality === "high" || nextQuality === "medium" || nextQuality === "low") {
      saveQuality = nextQuality;
      syncSaveQuality();
      toggleQualityPanel(false);
      return;
    }
    if (button.dataset.action === "toggle-quality") {
      toggleQualityPanel();
      return;
    }
    if (button.dataset.action === "toggle-beautify") {
      void saveBeautifyQuick(!applyBeautify);
      return;
    }
    const quickPreset = button.dataset.quickBeautifyPreset;
    if (quickPreset && quickPreset !== beautifyOptions.preset) {
      void saveBeautifyQuick(true, quickPreset);
      return;
    }
    if (button.dataset.action === "copy") {
      void copy();
    } else if (button.dataset.action === "copy-ocr-all") {
      void ocrModel?.copyAll();
    } else if (button.dataset.action === "save") {
      void save();
    } else if (button.dataset.action === "pin") {
      void pin();
    } else if (button.dataset.action === "capture-again") {
      void captureAgain();
    } else if (button.dataset.action === "update-pin") {
      void updatePin();
    } else if (button.dataset.action === "close") {
      closePreview();
    }
  });

  // 点在按钮文字上时 target 是 Text 节点,不能用 instanceof Element,
  // 否则标题栏会 startDragging,关闭/贴图的 click 被系统拖拽吃掉。
  const eventElement = (event: Event): Element | null => {
    const target = event.target;
    if (target instanceof Element) {
      return target;
    }
    return target instanceof Node ? target.parentElement : null;
  };

  let qualityPanelHadFocusOnPointerDown = false;

  // click 触发前 mousedown 的默认行为可能已把焦点移到 body。提前记住
  // 焦点是否来自面板，外部点击关闭时才能稳定归还到质量开关。
  document.addEventListener(
    "pointerdown",
    (event) => {
      qualityPanelHadFocusOnPointerDown =
        !saveQualityPanel.hidden &&
        saveQualityPanel.contains(document.activeElement) &&
        !(event.target instanceof Node && saveQualityRoot.contains(event.target));
    },
    { capture: true },
  );

  document.addEventListener("click", (event) => {
    if (
      !saveQualityPanel.hidden &&
      !(event.target instanceof Node && saveQualityRoot.contains(event.target))
    ) {
      toggleQualityPanel(false, qualityPanelHadFocusOnPointerDown);
    }
    qualityPanelHadFocusOnPointerDown = false;
  });

  pinBtn.addEventListener("pointerdown", (event) => event.stopPropagation());
  pinBtn.addEventListener("click", (event) => {
    event.preventDefault();
    event.stopPropagation();
    void pin();
  });

  const closeBtn = root.querySelector(".preview-close");
  if (closeBtn instanceof HTMLButtonElement) {
    closeBtn.addEventListener("pointerdown", (event) => event.stopPropagation());
    closeBtn.addEventListener("click", (event) => {
      event.preventDefault();
      event.stopPropagation();
      closePreview();
    });
  }

  root.querySelectorAll("[data-drag-handle]").forEach((handle) => {
    handle.addEventListener("mousedown", (event) => {
      if (!(event instanceof MouseEvent) || event.button !== 0) {
        return;
      }
      // 错误态提示条让位给文本选择:不吞 mousedown,CSS 已声明的
      // user-select:text/cursor:text 才真正可用,长错误串可拖选复制报障。
      if (handle.classList.contains("preview-note") && handle.classList.contains("is-error")) {
        return;
      }
      if (eventElement(event)?.closest("button")) {
        return;
      }
      event.preventDefault();
      void getCurrentWindow().startDragging();
    });
  });

  // 标注模块已处理编辑器/菜单/面板/选中与撤销快捷键(Escape/Delete/Ctrl+Z);
  // 这里保留取字(Esc 退出、Ctrl+A 全选、Ctrl+C 复制所选)、保存、复制与关闭。
  window.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || event.isComposing || event.keyCode === 229) {
      return;
    }
    // R6:裁剪模式只响应 Enter 确认与 Esc 取消,其它快捷键让位给选区调整。
    if (cropping) {
      if (event.key === "Escape") {
        event.preventDefault();
        exitCrop();
        return;
      }
      if (event.key === "Enter") {
        event.preventDefault();
        void confirmCrop();
        return;
      }
      return;
    }
    if (event.key === "Escape") {
      if (!saveQualityPanel.hidden) {
        event.preventDefault();
        toggleQualityPanel(false, true);
        return;
      }
      // R2:取字中先退出取字,再按一次才关预览;退出后恢复标注/复制/保存路径。
      if (ocrModel?.deactivate()) {
        event.preventDefault();
        return;
      }
      // R4:二维码识别中 Esc 同样先退出识别面板。
      if (qrModel?.deactivate()) {
        event.preventDefault();
        return;
      }
      // 走 closePreview 统一入口:invoke 失败有错误提示而不是静默。
      closePreview();
      return;
    }
    const mod = event.ctrlKey || event.metaKey;
    if (mod) {
      const key = event.key.toLowerCase();
      if (key === "s") {
        event.preventDefault();
        void save();
        return;
      }
      if (key === "=" || key === "+" || key === "-" || key === "0" || key === "1") {
        event.preventDefault();
        if (key === "0") {
          setZoom(null);
        } else if (key === "1") {
          setZoom(1);
        } else {
          stepZoom(key === "-" ? -1 : 1);
        }
        return;
      }
      // R2:取字中的 Ctrl+C/Ctrl+A 作用于识别文本;搜索框内的原生复制放行。
      if (ocrModel?.active === true && document.activeElement instanceof HTMLInputElement) {
        return;
      }
      if (key === "c" && ocrModel?.active === true) {
        event.preventDefault();
        void ocrModel.copySelected();
        return;
      }
      if (key === "a" && ocrModel?.active === true) {
        event.preventDefault();
        ocrModel.selectAll();
        return;
      }
      // R4:二维码识别中的 Ctrl+C 复制首条内容(面板按钮是主路径)。
      if (key === "c" && qrModel?.active === true) {
        event.preventDefault();
        void qrModel.copy(0);
        return;
      }
      if (key === "c") {
        if (
          document.activeElement instanceof HTMLTextAreaElement ||
          document.activeElement instanceof HTMLInputElement
        ) {
          return;
        }
        const selection = window.getSelection();
        if (selection && !selection.isCollapsed) {
          return;
        }
        event.preventDefault();
        void copy();
      }
      return;
    }
    if (event.altKey || event.shiftKey) {
      return;
    }
    if (
      document.activeElement instanceof HTMLTextAreaElement ||
      document.activeElement instanceof HTMLInputElement
    ) {
      return;
    }
    if (event.code === "Space" && isFrameScrollable()) {
      event.preventDefault();
      if (!spacePanReady) {
        spacePanReady = true;
        syncPanCursor();
      }
      return;
    }
    const key = event.key.toLowerCase();
    if (key === "o") {
      if (ocrBtn.hidden) {
        return;
      }
      event.preventDefault();
      activateOcr();
      return;
    }
    // 与工具条按钮同条件:隐藏/禁用即不响应,快捷键只是同一动作的键盘入口。
    if (key === "i" && !pinBtn.hidden && !pinBtn.disabled) {
      event.preventDefault();
      void pin();
      return;
    }
    const keyReady = (button: HTMLButtonElement): boolean =>
      !button.hidden && !button.disabled && button.getAttribute("aria-disabled") !== "true";
    if (key === "v" && keyReady(cropBtn)) {
      event.preventDefault();
      enterCrop();
      return;
    }
    if (key === "," && keyReady(rotateLeftBtn)) {
      event.preventDefault();
      void rotate("left");
      return;
    }
    if (key === "." && keyReady(rotateRightBtn)) {
      event.preventDefault();
      void rotate("right");
      return;
    }
    // 取字/二维码识别时，单键切回仍启用的标注工具。关闭的工具不响应。
    if (ocrModel?.active === true || qrModel?.active === true) {
      const next = annotationToolForKey(key);
      if (next && enabledAnnotation.has(next)) {
        event.preventDefault();
        editor?.setTool(next);
      }
    }
  });

  // 跨会话记忆:加载时读后端保存的上次样式、质量档位与「套用美化」普通选项
  // (读写失败均静默回退当前值)。取字是否出现由选区工具开关决定。
  const loadStyleDefaults = (): void => {
    void invoke<{
      annotationDefaults?: {
        color?: string;
        width?: number | null;
        textSize?: number | null;
        numberStart?: number;
      };
      export?: {
        quality?: ExportQuality;
        beautify?: Partial<BeautifyOptions>;
        applyBeautify?: boolean;
      };
    }>("get_ui_settings")
      .then((settings) => {
        const quality = settings?.export?.quality;
        if (quality === "high" || quality === "medium" || quality === "low") {
          saveQuality = quality;
          syncSaveQuality();
        }
        readBeautify(settings);
        editor?.setStyle(readAnnotationDefaults(settings));
        redraw();
      })
      .catch(() => undefined);
  };

  const readBeautify = (settings: {
    export?: {
      beautify?: Partial<BeautifyOptions>;
      applyBeautify?: boolean;
      filenameTemplate?: string;
      useFilenameTemplate?: boolean;
    };
  }): void => {
    applyBeautify = settings.export?.applyBeautify === true;
    storedFilenameTemplate = settings.export?.filenameTemplate ?? storedFilenameTemplate;
    storedUseFilenameTemplate = settings.export?.useFilenameTemplate === true;
    const stored = settings.export?.beautify;
    beautifyOptions = {
      preset: typeof stored?.preset === "string" && stored.preset.length > 0 ? stored.preset : DEFAULT_BEAUTIFY.preset,
      padding: typeof stored?.padding === "number" ? stored.padding : DEFAULT_BEAUTIFY.padding,
      radius: typeof stored?.radius === "number" ? stored.radius : DEFAULT_BEAUTIFY.radius,
      shadow: stored?.shadow !== false,
    };
    syncBeautifyBar();
  };

  const reloadAppearance = (): void => {
    void invoke<{
      export?: {
        beautify?: Partial<BeautifyOptions>;
        applyBeautify?: boolean;
        filenameTemplate?: string;
        useFilenameTemplate?: boolean;
      };
    }>("get_ui_settings")
      .then((settings) => {
        readBeautify(settings);
        applyBeautifyChrome();
      })
      .catch(() => undefined);
  };
  loadStyleDefaults();

  let previewLoad = 0;
  const loadWriteback = async (): Promise<string | null> => {
    try {
      const label = await invoke<string | null>("get_pin_writeback");
      return typeof label === "string" && label.length > 0 ? label : null;
    } catch {
      return null;
    }
  };
  const loadPreview = (): void => {
    const generation = ++previewLoad;
    loading = true;
    source = null;
    frame = null;
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    setNoteKey("preview.note.loading");
    syncActivity();
    const loadState = root.querySelector<HTMLElement>("[data-preview-load-state]")!;
    const loadLabel = root.querySelector<HTMLElement>("[data-load-label]")!;
    const loadSpinner = root.querySelector<HTMLElement>("[data-load-spinner]")!;
    const loadRetry = root.querySelector<HTMLButtonElement>("[data-action=retry-preview]")!;
    loadState.hidden = false;
    loadState.classList.remove("is-error");
    loadLabel.dataset.i18n = "preview.note.loading";
    loadLabel.textContent = t("preview.note.loading");
    loadSpinner.hidden = false;
    loadRetry.hidden = true;
    const finishLoading = (failed = false): void => {
      if (generation !== previewLoad) return;
      if (failed) {
        source = null;
        frame = null;
      }
      loading = false;
      loadState.hidden = !failed;
      loadState.classList.toggle("is-error", failed);
      loadSpinner.hidden = true;
      loadRetry.hidden = !failed;
      if (failed) {
        loadLabel.dataset.i18n = "preview.note.image_failed";
        loadLabel.textContent = t("preview.note.image_failed");
        // 失败时重试是画面中央的唯一恢复动作。焦点放上去，Enter 就能再载入。
        queueMicrotask(() => {
          if (generation === previewLoad && !loadRetry.hidden) {
            loadRetry.focus();
          }
        });
      }
      syncActivity();
    };
    // R6:新帧对应新坐标系,变换历史与裁剪模式一并复位。
    transformUndo = false;
    transformRedo = false;
    cropping = false;
    cropDragging = false;
    cropStart = null;
    cropCurrent = null;
    recordingContent = false;
    void (async () => {
      // 独立 IPC 并行读取,本次加载的代际校验仍覆盖全部结果。
      let bytes: ArrayBuffer;
      let writeback: string | null;
      try {
        const [label, context, pixels] = await Promise.all([
          loadWriteback(),
          invoke<{ mode: string; longCaptureEnabled: boolean }>("get_preview_context")
            .catch(() => ({ mode: "", longCaptureEnabled: false })),
          invoke<ArrayBuffer>("get_preview_frame"),
        ]);
        if (generation !== previewLoad) return;
        writeback = label;
        bytes = pixels;
        writebackLabel = label;
        longCaptureAgain = context.mode === "longcapture" && context.longCaptureEnabled;
        recordingContent = context.mode === "recording";
        syncWritebackUi();
        syncAgainUi();
        syncCropUi();
      } catch (error) {
        if (generation === previewLoad) {
          finishLoading(true);
          setNote(invokeError(error, t("preview.error.preview_missing")), "error");
        }
        return;
      }
      if (generation !== previewLoad) return;
      if (bytes.byteLength <= 24) {
        finishLoading(true);
        setNoteKey("preview.note.image_incomplete", undefined, "error");
        return;
      }
      const activeWriteback = writeback !== null;
      const header = new DataView(bytes);
      // 16..20:0=设置关闭自动复制,1=已复制,2=自动复制失败。
      const copyState = header.getUint32(16, true);
      // 20..24:随帧带入的即时标注 JSON 长度;其后是 JSON,再接 PNG。
      const annotationsLength = header.getUint32(20, true);
      const pngOffset = 24 + annotationsLength;
      if (pngOffset > bytes.byteLength) {
        finishLoading(true);
        setNoteKey("preview.note.image_incomplete", undefined, "error");
        return;
      }
      let carried: Annotation[] = [];
      if (annotationsLength > 0) {
        try {
          const parsed: unknown = JSON.parse(
            new TextDecoder().decode(new Uint8Array(bytes, 24, annotationsLength)),
          );
          if (Array.isArray(parsed)) carried = parsed as Annotation[];
        } catch {
          carried = [];
        }
      }
      const payload: PreviewFrame = {
        width: header.getUint32(0, true),
        height: header.getUint32(4, true),
        scale: header.getFloat64(8, true),
      };
      frame = payload;
      canvas.width = payload.width;
      canvas.height = payload.height;
      const image = new Image();
      const imageUrl = URL.createObjectURL(new Blob([new Uint8Array(bytes, pngOffset)], { type: "image/png" }));
      image.onload = () => {
        URL.revokeObjectURL(imageUrl);
        if (generation !== previewLoad) return;
        source = document.createElement("canvas");
        source.width = payload.width;
        source.height = payload.height;
        const sourceCtx = source.getContext("2d");
        if (!sourceCtx) {
          finishLoading(true);
          setNoteKey("preview.note.image_failed", undefined, "error");
          return;
        }
        sourceCtx.drawImage(image, 0, 0, payload.width, payload.height);
        finishLoading();
        // 选区即时标注并入可编辑列表:撤销栈从零开始,序号继续递增。
        editor?.setAnnotations(carried);
        void invoke<boolean>("take_pending_preview_ocr")
          .then((startOcr) => {
            if (generation === previewLoad && startOcr) {
              activateOcr();
            }
          })
          .catch(() => undefined);
        // R4:壳上的「识别二维码」在预览路径打开后同样自动开始识别。
        void invoke<boolean>("take_pending_preview_qr")
          .then((startQr) => {
            if (generation === previewLoad && startQr) {
              activateQr();
            }
          })
          .catch(() => undefined);
        // 携带说明与复制状态共用同一提示条:先登记携带前缀,再写复制状态,
        // 二者合并可见(review P3:分别写入会互相覆盖)。
        carriedNoteSource =
          carried.length > 0 ? { key: "preview.note.inline_annotations" } : null;
        if (activeWriteback) {
          setCopied({ key: "preview.copied_writeback", text: "" }, "feedback");
        } else if (copyState === 1) {
          setCopied({ key: "preview.copied_clean", text: "" }, "success");
        } else if (copyState === 2) {
          setCopied({ key: "preview.copied_manual_failed", text: "" }, "error");
        } else {
          setCopied({ key: "preview.copied_disabled", text: "" }, "feedback");
        }
        redraw();
      };
      image.onerror = () => {
        URL.revokeObjectURL(imageUrl);
        finishLoading(true);
        if (generation === previewLoad) setNoteKey("preview.note.image_failed", undefined, "error");
      };
      image.src = imageUrl;
    })();
  };

  // R6:变换后只重拉像素(不重置标注/取字模型态与提示):帧尺寸已由命令
  // 返回值更新,PNG 头与其一致。generation 与 loadPreview 共用同一序列。
  const loadFramePixels = (generation: number): Promise<boolean> =>
    new Promise((resolve) => {
      void (async () => {
        let bytes: ArrayBuffer;
        try {
          bytes = await invoke<ArrayBuffer>("get_preview_frame");
        } catch (error) {
          if (generation === previewLoad) {
            setNote(invokeError(error, t("preview.error.preview_missing")), "error");
          }
          resolve(false);
          return;
        }
        if (generation !== previewLoad) {
          resolve(false);
          return;
        }
        if (bytes.byteLength <= 24) {
          setNoteKey("preview.note.image_incomplete", undefined, "error");
          resolve(false);
          return;
        }
        const header = new DataView(bytes);
        const annotationsLength = header.getUint32(20, true);
        const pngOffset = 24 + annotationsLength;
        if (pngOffset > bytes.byteLength) {
          setNoteKey("preview.note.image_incomplete", undefined, "error");
          resolve(false);
          return;
        }
        const image = new Image();
        const imageUrl = URL.createObjectURL(
          new Blob([new Uint8Array(bytes, pngOffset)], { type: "image/png" }),
        );
        image.onload = () => {
          URL.revokeObjectURL(imageUrl);
          if (generation !== previewLoad) {
            resolve(false);
            return;
          }
          source = document.createElement("canvas");
          source.width = canvas.width;
          source.height = canvas.height;
          const sourceCtx = source.getContext("2d");
          if (!sourceCtx) {
            setNoteKey("preview.note.image_failed", undefined, "error");
            resolve(false);
            return;
          }
          sourceCtx.drawImage(image, 0, 0, canvas.width, canvas.height);
          redraw();
          resolve(true);
        };
        image.onerror = () => {
          URL.revokeObjectURL(imageUrl);
          if (generation === previewLoad) {
            setNoteKey("preview.note.image_failed", undefined, "error");
          }
          resolve(false);
        };
        image.src = imageUrl;
      })();
    });

  // R6:应用重基结果:帧尺寸/标注/取字同一仿射变换;标注栈按 setAnnotations
  // 语义清空,撤销/重做可用性随命令返回值更新。
  const applyTransformResult = async (
    result: PreviewTransformResult,
    feedbackKey: CatalogKey,
  ): Promise<void> => {
    if (
      !result ||
      !Number.isInteger(result.width) || result.width <= 0 ||
      !Number.isInteger(result.height) || result.height <= 0 ||
      !Array.isArray(result.annotations)
    ) {
      throw new Error(t("preview.error.transform_fallback"));
    }
    const generation = ++previewLoad;
    transformUndo = result.canUndo;
    transformRedo = result.canRedo;
    frame = { width: result.width, height: result.height, scale: frame?.scale ?? 1 };
    canvas.width = result.width;
    canvas.height = result.height;
    cropping = false;
    cropDragging = false;
    cropStart = null;
    cropCurrent = null;
    editor?.setAnnotations(result.annotations);
    ocrModel?.setDocument(result.ocr);
    // 二维码结果没有坐标重映射:旋转/裁剪后旧内容与码身矩形都已过期,
    // 清空缓存,下一次识别按变换后的当前帧重新解码。
    qrModel?.reset();
    const loaded = await loadFramePixels(generation);
    if (generation !== previewLoad) {
      return;
    }
    syncCropUi();
    if (!loaded) {
      return;
    }
    editor?.setTool(editor.tool());
    setNoteKey(feedbackKey, undefined, "success");
    redraw();
  };

  const performTransform = async (
    request: () => Promise<PreviewTransformResult>,
    feedbackKey: CatalogKey,
  ): Promise<void> => {
    if (busy || loading) {
      pulseNote();
      return;
    }
    if (!frame) {
      return;
    }
    editor?.commitText();
    setBusy(true);
    syncCropUi();
    setNoteKey("preview.note.transforming");
    try {
      const result = await request();
      await applyTransformResult(result, feedbackKey);
    } catch (error) {
      setNote(invokeError(error, t("preview.error.transform_fallback")), "error");
    } finally {
      setBusy(false);
      syncCropUi();
    }
  };

  const rotate = (direction: "left" | "right"): Promise<void> =>
    performTransform(
      () =>
        invoke<PreviewTransformResult>("rotate_preview", {
          direction,
          annotations: editor?.annotations() ?? [],
        }),
      direction === "left" ? "preview.note.rotated_left" : "preview.note.rotated_right",
    );

  // R6:确认裁剪:前端先按同一最小边长提示,越界/过小由 Rust 拒绝并本地化说明;
  // 失败保持裁剪模式与选区,取消(exitCrop)不产生任何副作用。
  const confirmCrop = async (): Promise<void> => {
    if (!cropping || busy) {
      return;
    }
    cropDragging = false;
    const rect = cropRect();
    if (!rect) {
      return;
    }
    if (rect.width < MIN_CROP_EDGE || rect.height < MIN_CROP_EDGE) {
      setNoteKey("error.preview.crop_too_small", { detail: MIN_CROP_EDGE }, "error");
      return;
    }
    editor?.commitText();
    setBusy(true);
    syncCropUi();
    setNoteKey("preview.note.transforming");
    try {
      const result = await invoke<PreviewTransformResult>("crop_preview", {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
        annotations: editor?.annotations() ?? [],
      });
      await applyTransformResult(result, "preview.note.cropped");
    } catch (error) {
      setNote(invokeError(error, t("preview.error.transform_fallback")), "error");
    } finally {
      setBusy(false);
      syncCropUi();
    }
  };

  // R6:撤销/重做回退(标注编辑器栈为空时由 Ctrl+Z/Y 与工具条按钮触发)。
  const undoTransform = (): boolean => {
    if (!transformUndo || busy) {
      return false;
    }
    void performTransform(
      () => invoke<PreviewTransformResult>("undo_preview_transform"),
      "preview.note.transform_undone",
    );
    return true;
  };

  const redoTransform = (): boolean => {
    if (!transformRedo || busy || (editor?.canUndo() ?? false)) {
      return false;
    }
    void performTransform(
      () => invoke<PreviewTransformResult>("redo_preview_transform"),
      "preview.note.transform_redone",
    );
    return true;
  };

  void listen("export-appearance-changed", () => {
    reloadAppearance();
  });

  let chromeLayoutFrame = 0;
  const chromeObserver = new ResizeObserver(() => {
    cancelAnimationFrame(chromeLayoutFrame);
    chromeLayoutFrame = requestAnimationFrame(applyBeautifyChrome);
  });
  chromeObserver.observe(frameEl);

  void listen("preview-reload", () => {
    // R6:新帧的变换历史与裁剪模式随 loadPreview 复位;先退出裁剪界面态。
    transformUndo = false;
    transformRedo = false;
    cropping = false;
    cropDragging = false;
    cropStart = null;
    cropCurrent = null;
    // 新帧可能带入选区即时标注(R21):列表随帧在 loadPreview 中恢复,
    // 这里先清空避免旧编辑态残留。取字/二维码模型也不保留上一帧的结果。
    ocrModel?.reset();
    qrModel?.reset();
    editor?.setAnnotations([]);
    editor?.cancelText();
    syncCropUi();
    // 携带说明随新帧重算(image.onload);先清空,避免加载失败时残留旧前缀。
    carriedNoteSource = null;
    // R7:入口随新帧的会话模式重算,先隐藏避免跨帧误显。
    longCaptureAgain = false;
    syncAgainUi();
    // 样式默认只在首次加载，不在 reload 重置。工具开关每次重载都重读。
    loadRegionTools();
    loadPreview();
  });
  loadPreview();

  // 语言切换:静态标签由 main 的 applyTranslations 更新;这里刷新标注模块与
  // 取字/二维码模型组合出的本地化标签,并重渲染来源可解析的提示条。
  const refreshOptionLabels = (): void => {
    editor?.refreshLabels();
    ocrModel?.refreshLabels();
    qrModel?.refreshLabels();
    saveQualityRoot.querySelectorAll<HTMLButtonElement>("[data-save-quality]").forEach((button) => {
      const option = SAVE_QUALITIES.find((item) => item.value === button.dataset.saveQuality);
      if (option) {
        button.textContent = t(option.labelKey);
        button.dataset.tooltip = t(option.titleKey);
      }
    });
    quickBeautifyPresetsEl
      .querySelectorAll<HTMLButtonElement>("[data-quick-beautify-preset]")
      .forEach((button) => {
        const preset = QUICK_BEAUTIFY_PRESETS.find((item) => item.id === button.dataset.quickBeautifyPreset);
        if (preset) {
          const name = t(preset.labelKey);
          button.setAttribute("aria-label", name);
          button.dataset.tooltip = t("preview.beautify.preset_title", { preset: name });
        }
      });
  };

  syncSaveQuality();
  reserveCopyWidth();
  void document.fonts.ready.then(() => {
    if (!root.isConnected) {
      return;
    }
    if (copyBtn instanceof HTMLButtonElement) {
      reserveCopyWidth();
    }
    reserveSaveWidth();
    cropHintWidthByLang.clear();
    cropHintHeightByBox.clear();
    cropHintStageWidth = -1;
    cropSizeWidthCache.clear();
    if (!cropBar.hidden) {
      reserveCropHint();
      reserveCropSize();
    }
  });
  return () => {
    refreshOptionLabels();
    syncSaveQuality();
    reserveCopyWidth();
    renderNote();
    // R2:禁用原因词条随语言切换重渲染。
    syncCropUi();
    syncDimensions();
    placeCropBar();
    const ocrDivider = root.querySelector(".preview-ocr-divider");
    if (ocrDivider instanceof HTMLElement) {
      const resizeLabel = t("preview.ocr_panel.resize");
      ocrDivider.setAttribute("aria-label", resizeLabel);
      ocrDivider.title = resizeLabel;
    }
    if (copyBtn instanceof HTMLButtonElement && copyBtn.classList.contains("is-copied")) {
      const copiedLabel = copyBtn.querySelector("span");
      if (copiedLabel) {
        copiedLabel.textContent = t("preview.action.copied");
      }
      copyBtn.dataset.tooltip = t("preview.action.copied");
      setCopyIcon(true);
    }
  };
}

type Point = { x: number; y: number };

interface BeautifyOptions {
  preset: string;
  padding: number;
  radius: number;
  shadow: boolean;
}

interface BeautifyLayout {
  padding: number;
  radius: number;
  shadowMargin: number;
  origin: number;
  outputWidth: number;
  outputHeight: number;
}

const BEAUTIFY_MAX_PADDING = 240;
const BEAUTIFY_MAX_RADIUS = 160;

const DEFAULT_BEAUTIFY: BeautifyOptions = {
  preset: "paper",
  padding: 32,
  radius: 16,
  shadow: true,
};

/// 与 `beautify.rs` 的 PRESETS 同色。渐变方向为左上到右下。
const BEAUTIFY_BACKGROUNDS: Record<string, string> = {
  paper: "#f4f1ea",
  slate: "#334155",
  ink: "#0b1220",
  dawn: "linear-gradient(to bottom right, #fde68a, #fb7185)",
  ocean: "linear-gradient(to bottom right, #38bdf8, #1e3a8a)",
  dusk: "linear-gradient(to bottom right, #312e81, #f472b6)",
};

function beautifyBackground(preset: string): string {
  return BEAUTIFY_BACKGROUNDS[preset] ?? BEAUTIFY_BACKGROUNDS.paper;
}

/// 与 Rust `beautify::shadow_margin` / `layout` 同一整数公式。
function beautifyShadowMargin(radius: number, shadow: boolean): number {
  if (!shadow) {
    return 0;
  }
  return Math.min(48, Math.max(12, 12 + Math.floor(radius / 2)));
}

function beautifyLayout(width: number, height: number, options: BeautifyOptions): BeautifyLayout {
  const padding = Math.min(BEAUTIFY_MAX_PADDING, Math.max(0, Math.floor(options.padding)));
  const maxRadius = Math.min(BEAUTIFY_MAX_RADIUS, Math.floor(width / 2), Math.floor(height / 2));
  const radius = Math.min(Math.max(0, maxRadius), Math.max(0, Math.floor(options.radius)));
  const shadowMargin = beautifyShadowMargin(radius, options.shadow);
  const origin = padding + shadowMargin;
  return {
    padding,
    radius,
    shadowMargin,
    origin,
    outputWidth: width + origin * 2,
    outputHeight: height + origin * 2,
  };
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function fileNameFromPath(path: string | null | undefined): string | null {
  if (!path) {
    return null;
  }
  const parts = path.split(/[\\/]/);
  const name = parts[parts.length - 1];
  return name.length > 0 ? name : null;
}

function invokeError(error: unknown, fallback: string): string {
  if (typeof error === "string" && error.trim()) {
    return error;
  }
  if (error && typeof error === "object" && "message" in error) {
    const message = String((error as { message: unknown }).message);
    if (message.trim()) {
      return message;
    }
  }
  return fallback;
}
