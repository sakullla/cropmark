use serde::{Deserialize, Serialize};

use crate::i18n;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptureMode {
    Region,
    Window,
    Fullscreen,
    /// R1 手动滚动长截图:入口在托盘与选区壳(设置开关控制),无全局快捷键。
    LongCapture,
    /// R3 录屏:入口在托盘与选区壳(设置录屏开关控制),无全局快捷键。
    Recording,
}

impl CaptureMode {
    /// 可绑定全局快捷键的模式集合(R1 长截图与 R3 录屏无热键,不在此列)。
    pub const ALL: [CaptureMode; 3] = [Self::Region, Self::Window, Self::Fullscreen];
}

/// 全屏采集目标。热键与关闭多屏开关时保持指针所在屏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullscreenTarget {
    Pointer,
    Monitor(String),
    All,
}

/// 抓取失败后的可重试请求上下文：在清空失败会话前保留，供错误窗「重试」复用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetryRequest {
    Capture {
        mode: CaptureMode,
        delay_ms: u64,
        target: FullscreenTarget,
    },
    LastRegion {
        delay_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureError {
    pub kind: CaptureErrorKind,
    /// 生成时按当时的界面语言解析后的文案;键与参数保留,供语言切换后重解析。
    pub message: String,
    pub hint: Option<String>,
    #[serde(skip)]
    template: Option<Box<ErrorTemplate>>,
    #[serde(skip)]
    pub retry: Option<RetryRequest>,
}

/// 词条键 + 参数 + 提示键:语言切换后据此重新解析 message/hint。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ErrorTemplate {
    key: String,
    params: Vec<(String, String)>,
    hint_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CaptureErrorKind {
    Permission,
    Api,
    InvalidBuffer,
    Unavailable,
    /// 平台组件在有界等待内未响应(ADR-17):明确报错而不是永久挂起,可重试。
    Timeout,
    Cancelled,
}

impl CaptureError {
    fn from_parts(
        kind: CaptureErrorKind,
        key: &str,
        params: &[(&str, &str)],
        hint_key: Option<&str>,
    ) -> Self {
        Self {
            kind,
            message: i18n::tp(key, params),
            hint: hint_key.map(i18n::t),
            template: Some(Box::new(ErrorTemplate {
                key: key.to_string(),
                params: params
                    .iter()
                    .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                    .collect(),
                hint_key: hint_key.map(str::to_string),
            })),
            retry: None,
        }
    }

    /// 按当前语言重新解析(语言切换后刷新已打开的错误窗);无键的历史消息原样返回。
    pub fn localized(&self) -> Self {
        let Some(template) = self.template.as_deref() else {
            return self.clone();
        };
        let params: Vec<(&str, &str)> = template
            .params
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        Self::from_parts(
            self.kind,
            &template.key,
            &params,
            template.hint_key.as_deref(),
        )
        .with_retry(self.retry.clone())
    }

    pub fn with_retry(mut self, retry: Option<RetryRequest>) -> Self {
        self.retry = retry;
        self
    }

    pub fn can_retry(&self) -> bool {
        self.retry.is_some() && !self.is_cancelled()
    }

    pub fn permission(key: &str, hint_key: &str) -> Self {
        Self::from_parts(CaptureErrorKind::Permission, key, &[], Some(hint_key))
    }

    pub fn api(key: &str) -> Self {
        Self::from_parts(CaptureErrorKind::Api, key, &[], None)
    }

    /// 带系统原始原因的参数化接口错误(`{detail}` 保留原样,不做翻译)。
    pub fn api_detail(key: &str, detail: &str) -> Self {
        Self::from_parts(CaptureErrorKind::Api, key, &[("detail", detail)], None)
    }

    /// 缓冲类错误的原因本身也是词条键,生成时解析为当前语言。
    pub fn invalid_buffer(reason_key: &str) -> Self {
        let reason = i18n::t(reason_key);
        Self::from_parts(
            CaptureErrorKind::InvalidBuffer,
            "error.capture.invalid_buffer",
            &[("reason", &reason)],
            None,
        )
    }

    pub fn unavailable(key: &str) -> Self {
        Self::from_parts(CaptureErrorKind::Unavailable, key, &[], None)
    }

    /// 有界等待超时(ADR-17):message/hint 都走词条,语言切换后可重解析。
    pub fn timeout(key: &str, hint_key: &str) -> Self {
        Self::from_parts(CaptureErrorKind::Timeout, key, &[], Some(hint_key))
    }

    /// 平台层返回的原始系统文案(如 C 层错误串):系统级文案不纳入词条覆盖,
    /// 按原样展示;保持无模板,语言切换时原样保留。
    pub fn platform_message(message: String) -> Self {
        Self {
            kind: CaptureErrorKind::Unavailable,
            message,
            hint: None,
            template: None,
            retry: None,
        }
    }

    pub fn cancelled() -> Self {
        Self {
            kind: CaptureErrorKind::Cancelled,
            message: String::new(),
            hint: None,
            template: None,
            retry: None,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.kind == CaptureErrorKind::Cancelled
    }

    pub fn user_message(&self) -> String {
        match &self.hint {
            Some(hint) if !hint.is_empty() => format!("{}\n{hint}", self.message),
            _ => self.message.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformFailure {
    PermissionDenied,
    Api(String),
    NoInterface(String),
    BufferEmpty,
    BufferZeroSize,
    BufferUninitialized,
}

pub fn classify_platform_failure(failure: PlatformFailure) -> CaptureError {
    match failure {
        PlatformFailure::PermissionDenied => {
            CaptureError::permission("error.capture.no_permission", permission_hint_key())
        }
        PlatformFailure::Api(detail) => {
            if detail.is_empty() {
                CaptureError::api("error.capture.api")
            } else {
                CaptureError::api_detail("error.capture.api_detail", &detail)
            }
        }
        PlatformFailure::NoInterface(_detail) => {
            CaptureError::unavailable("error.capture.no_interface")
        }
        PlatformFailure::BufferEmpty => CaptureError::invalid_buffer("error.capture.buffer_empty"),
        PlatformFailure::BufferZeroSize => {
            CaptureError::invalid_buffer("error.capture.buffer_zero_size")
        }
        PlatformFailure::BufferUninitialized => {
            CaptureError::invalid_buffer("error.capture.buffer_uninitialized")
        }
    }
}

pub fn permission_hint_key() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "error.capture.permission_hint_macos"
    }
    #[cfg(windows)]
    {
        "error.capture.permission_hint_windows"
    }
    #[cfg(target_os = "linux")]
    {
        "error.capture.permission_hint_linux"
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        "error.capture.permission_hint_other"
    }
}

pub fn permission_hint() -> String {
    i18n::t(permission_hint_key())
}

impl From<CaptureError> for String {
    fn from(value: CaptureError) -> Self {
        value.user_message()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_error_classification_localization_and_retry_contract() {
        let perm = classify_platform_failure(PlatformFailure::PermissionDenied);
        assert_eq!(perm.kind, CaptureErrorKind::Permission);
        assert_eq!(perm.hint.as_deref(), Some(permission_hint().as_str()));
        assert!(perm.user_message().contains('\n'));

        let api = classify_platform_failure(PlatformFailure::Api("dwm-0x80070005".into()));
        assert_eq!(api.kind, CaptureErrorKind::Api);
        assert!(api.message.contains("dwm-0x80070005"));

        let retry = RetryRequest::Capture {
            mode: CaptureMode::Region,
            delay_ms: 0,
            target: FullscreenTarget::Pointer,
        };
        let timeout = CaptureError::timeout("error.capture.api", permission_hint_key())
            .with_retry(Some(retry.clone()));
        assert_eq!(timeout.kind, CaptureErrorKind::Timeout);
        assert!(timeout.can_retry());
        assert_eq!(timeout.localized().retry, Some(retry));

        let cancelled = CaptureError::cancelled().with_retry(Some(RetryRequest::LastRegion { delay_ms: 0 }));
        assert!(cancelled.is_cancelled());
        assert!(!cancelled.can_retry());

        let raw = CaptureError::platform_message("raw os failure".into());
        assert_eq!(raw.localized().message, "raw os failure");

        let json = serde_json::to_string(&timeout).expect("serialize");
        assert!(json.contains("\"kind\":\"timeout\""));
        assert!(!json.contains("retry"));
    }
}
