//! PinCrop 桌面管理面板（基于 `cpui` 纯 CPU 渲染，暖纸浅色极简工作台）。

pub mod bridge;
pub mod ui;

pub use bridge::{
    ActiveFloatItem, ActiveFloatKind, DashboardBridge, FloatLivePreview, SavedBookmarkItem,
    SavedWorkspaceItem, TargetChromeTabItem, TargetTerminalItem, TargetWindowItem,
    TerminalPreviewLine, TerminalPreviewSpan, UiCommand, WM_APP_DASHBOARD_CMD,
    WorkspacePreviewBox, extract_url_domain,
};
pub use ui::run_dashboard;
