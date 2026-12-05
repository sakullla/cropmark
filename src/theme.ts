import { emit, listen } from "@tauri-apps/api/event";

// 界面主题（跟随系统 / 浅色 / 深色）与主题强调色（钴蓝 / 鸢尾 / 琥珀 / 翡翠 / 石墨）。
// 选择写入 localStorage，并通过事件同步到其它已打开的窗口；所有视图在挂载前调用
// initTheme 以避免首帧闪变。
export type ThemeSetting = "system" | "light" | "dark";
export type AccentSetting = "cobalt" | "iris" | "amber" | "jade" | "graphite";

export const ACCENT_PRESETS: readonly AccentSetting[] = [
  "cobalt",
  "iris",
  "amber",
  "jade",
  "graphite",
];

const THEME_STORAGE_KEY = "cropmark.theme";
const ACCENT_STORAGE_KEY = "cropmark.accent";
const THEME_EVENT = "theme-changed";
const ACCENT_EVENT = "accent-changed";

let currentTheme: ThemeSetting = "system";
let currentAccent: AccentSetting = "cobalt";
let started = false;
const listeners = new Set<() => void>();

function notifyListeners(): void {
  for (const listener of listeners) {
    listener();
  }
}

function isTheme(value: unknown): value is ThemeSetting {
  return value === "system" || value === "light" || value === "dark";
}

function isAccent(value: unknown): value is AccentSetting {
  return (
    value === "cobalt" ||
    value === "iris" ||
    value === "amber" ||
    value === "jade" ||
    value === "graphite"
  );
}

function storedTheme(): ThemeSetting {
  try {
    const value = localStorage.getItem(THEME_STORAGE_KEY);
    return isTheme(value) ? value : "system";
  } catch {
    return "system";
  }
}

function storedAccent(): AccentSetting {
  try {
    const value = localStorage.getItem(ACCENT_STORAGE_KEY);
    return isAccent(value) ? value : "cobalt";
  } catch {
    return "cobalt";
  }
}

export function getTheme(): ThemeSetting {
  return currentTheme;
}

export function getAccent(): AccentSetting {
  return currentAccent;
}

export function onThemeChanged(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function applyTheme(theme: ThemeSetting): void {
  currentTheme = theme;
  const root = document.documentElement;
  if (theme === "system") {
    delete root.dataset.theme;
  } else {
    root.dataset.theme = theme;
  }
}

export function applyAccent(accent: AccentSetting): void {
  currentAccent = accent;
  const root = document.documentElement;
  if (accent === "cobalt") {
    delete root.dataset.accent;
  } else {
    root.dataset.accent = accent;
  }
}

export async function initTheme(): Promise<void> {
  applyTheme(storedTheme());
  applyAccent(storedAccent());
  if (started) {
    return;
  }
  started = true;
  try {
    await Promise.all([
      listen<ThemeSetting>(THEME_EVENT, (event) => {
        if (isTheme(event.payload) && event.payload !== currentTheme) {
          applyTheme(event.payload);
          notifyListeners();
        }
      }),
      listen<AccentSetting>(ACCENT_EVENT, (event) => {
        if (isAccent(event.payload) && event.payload !== currentAccent) {
          applyAccent(event.payload);
          notifyListeners();
        }
      }),
    ]);
  } catch {
    // 浏览器直开或宿主未就绪时仅使用本地状态。
  }
  window.addEventListener("storage", (event) => {
    if (event.key === THEME_STORAGE_KEY) {
      applyTheme(isTheme(event.newValue) ? event.newValue : "system");
      notifyListeners();
    } else if (event.key === ACCENT_STORAGE_KEY) {
      applyAccent(isAccent(event.newValue) ? event.newValue : "cobalt");
      notifyListeners();
    }
  });
  try {
    window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => {
      if (currentTheme === "system") {
        notifyListeners();
      }
    });
  } catch {
    // matchMedia listener unavailable
  }
}

export function setTheme(theme: ThemeSetting): void {
  if (theme === currentTheme) {
    return;
  }
  applyTheme(theme);
  notifyListeners();
  try {
    localStorage.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    // 存储不可用时仍立即生效，只是不跨会话保留。
  }
  void emit(THEME_EVENT, theme).catch(() => undefined);
}

export function setAccent(accent: AccentSetting): void {
  if (accent === currentAccent) {
    return;
  }
  applyAccent(accent);
  notifyListeners();
  try {
    localStorage.setItem(ACCENT_STORAGE_KEY, accent);
  } catch {
    // 存储不可用时仍立即生效，只是不跨会话保留。
  }
  void emit(ACCENT_EVENT, accent).catch(() => undefined);
}
