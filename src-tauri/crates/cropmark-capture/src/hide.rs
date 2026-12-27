use std::time::{Duration, Instant};

use super::error::CaptureError;

#[allow(dead_code)]
pub const PRODUCT_SURFACES: [&str; 7] = [
    "preview",
    "hub",
    "settings",
    "history",
    "guide",
    "record-preview",
    "tray-popup",
];
#[allow(dead_code)]
pub const SESSION_SURFACES: [&str; 3] = ["overlay", "capture-delay", "capture-error"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceKind {
    Preview,
    Hub,
    Settings,
    History,
    Guide,
    RecordPreview,
    TrayPopup,
    Overlay,
    Delay,
    Error,
}

impl SurfaceKind {
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Hub => "hub",
            Self::Settings => "settings",
            Self::History => "history",
            Self::Guide => "guide",
            Self::RecordPreview => "record-preview",
            Self::TrayPopup => "tray-popup",
            Self::Overlay => "overlay",
            Self::Delay => "capture-delay",
            Self::Error => "capture-error",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "preview" => Some(Self::Preview),
            "hub" => Some(Self::Hub),
            "settings" => Some(Self::Settings),
            "history" => Some(Self::History),
            "guide" => Some(Self::Guide),
            "record-preview" => Some(Self::RecordPreview),
            "tray-popup" => Some(Self::TrayPopup),
            "overlay" => Some(Self::Overlay),
            "capture-delay" => Some(Self::Delay),
            "capture-error" => Some(Self::Error),
            _ => None,
        }
    }

    pub fn restore_on_cancel(self) -> bool {
        matches!(
            self,
            Self::Preview
                | Self::Hub
                | Self::Settings
                | Self::History
                | Self::Guide
                | Self::RecordPreview
                | Self::TrayPopup
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedSurface {
    pub label: String,
    pub kind: SurfaceKind,
    pub was_visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HideWait {
    pub recorded: Vec<RecordedSurface>,
    hide_requested: bool,
    hide_presented: bool,
    still_visible: bool,
}

impl HideWait {
    pub fn record(surfaces: Vec<RecordedSurface>) -> Self {
        Self {
            recorded: surfaces,
            hide_requested: false,
            hide_presented: false,
            still_visible: true,
        }
    }

    pub fn request_hide(&mut self) {
        self.hide_requested = true;
        self.hide_presented = false;
        self.still_visible = self.recorded.iter().any(|surface| surface.was_visible);
    }

    pub fn mark_unmapped(&mut self) {
        self.still_visible = false;
    }

    pub fn mark_presented(&mut self) {
        if self.hide_requested && !self.still_visible {
            self.hide_presented = true;
        }
    }

    pub fn can_capture(&self) -> bool {
        self.hide_requested && self.hide_presented && !self.still_visible
    }

    pub fn commit_presented(
        &mut self,
        surfaces_hidden: bool,
        tray_gone: bool,
    ) -> Result<(), CaptureError> {
        if !surfaces_hidden || !tray_gone {
            return Err(hide_not_presented_error());
        }
        self.mark_unmapped();
        self.mark_presented();
        grab_allowed(self)
    }

    pub fn restore_on_cancel(&self) -> Vec<RecordedSurface> {
        self.recorded
            .iter()
            .filter(|surface| surface.was_visible && surface.kind.restore_on_cancel())
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureAt {
    Now,
    OnExpiry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelayPlan {
    pub delay_ms: u64,
    pub hide_before_delay: bool,
    pub overlay_during_delay: bool,
    pub capture_at: CaptureAt,
}

pub fn plan_delay(delay_ms: u64) -> DelayPlan {
    DelayPlan {
        delay_ms,
        hide_before_delay: true,
        overlay_during_delay: false,
        capture_at: if delay_ms == 0 {
            CaptureAt::Now
        } else {
            CaptureAt::OnExpiry
        },
    }
}

pub fn hide_not_presented_error() -> CaptureError {
    CaptureError::api("error.capture.hide_failed")
}

pub fn grab_allowed(wait: &HideWait) -> Result<(), CaptureError> {
    if wait.can_capture() {
        Ok(())
    } else {
        Err(hide_not_presented_error())
    }
}

pub fn wait_until_hidden<F>(mut is_visible: F, timeout: Duration) -> bool
where
    F: FnMut() -> bool,
{
    let start = Instant::now();
    loop {
        if !is_visible() {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}

pub fn wait_compositor_presented() {
    #[cfg(windows)]
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmFlush();
    }
    std::thread::sleep(Duration::from_millis(8));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible(label: &str) -> RecordedSurface {
        RecordedSurface {
            label: label.to_string(),
            kind: SurfaceKind::from_label(label).unwrap(),
            was_visible: true,
        }
    }

    #[test]
    fn hide_gate_delay_plan_and_cancel_restore_contract() {
        let mut wait = HideWait::record(vec![
            visible("preview"),
            visible("hub"),
            visible("settings"),
            visible("history"),
            visible("guide"),
            visible("record-preview"),
            RecordedSurface {
                label: "tray-popup".into(),
                kind: SurfaceKind::TrayPopup,
                was_visible: false,
            },
            visible("overlay"),
            visible("capture-delay"),
            visible("capture-error"),
        ]);
        assert!(!wait.can_capture());
        assert!(grab_allowed(&wait).is_err());

        wait.request_hide();
        assert!(wait.commit_presented(false, true).is_err());
        assert!(wait.commit_presented(true, false).is_err());
        assert!(!wait.can_capture());

        assert!(wait.commit_presented(true, true).is_ok());
        assert!(wait.can_capture());
        assert!(grab_allowed(&wait).is_ok());

        let restored: Vec<_> = wait
            .restore_on_cancel()
            .into_iter()
            .map(|s| s.label)
            .collect();
        assert_eq!(
            restored,
            [
                "preview",
                "hub",
                "settings",
                "history",
                "guide",
                "record-preview"
            ]
        );

        let immediate = plan_delay(0);
        assert!(immediate.hide_before_delay && !immediate.overlay_during_delay);
        assert_eq!(immediate.capture_at, CaptureAt::Now);
        let delayed = plan_delay(3000);
        assert!(delayed.hide_before_delay && !delayed.overlay_during_delay);
        assert_eq!(delayed.capture_at, CaptureAt::OnExpiry);

        assert!(!wait_until_hidden(|| true, Duration::from_millis(16)));
        let mut ticks = 2;
        assert!(wait_until_hidden(
            || {
                if ticks == 0 {
                    false
                } else {
                    ticks -= 1;
                    true
                }
            },
            Duration::from_millis(200),
        ));
    }
}
