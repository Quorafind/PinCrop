//! PinCrop 桌面管理面板（基于 `cpui` 纯 CPU 渲染，零渐变极简暗色设计）。

pub mod bridge;
pub mod ui;

pub use bridge::{
    ActiveFloatItem, ActiveFloatKind, DashboardBridge, FloatLivePreview, SavedBookmarkItem,
    SavedWorkspaceItem, TargetChromeTabItem, TargetTerminalItem, TargetWindowItem,
    TerminalPreviewLine, TerminalPreviewSpan, UiCommand, WM_APP_DASHBOARD_CMD, extract_url_domain,
};
pub use ui::run_dashboard;
