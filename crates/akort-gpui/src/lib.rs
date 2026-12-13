//! Akort desktop in GPUI: tokens, brand, pure geometry and Tree math, the shared `DesktopSession` and the view seam.

pub use akort_client::v1;

pub mod assets;
pub mod brand;
pub mod components;
pub mod layout;
pub mod perf;
pub mod session;
pub mod theme;
pub mod views;

pub use assets::AkortAssets;
pub use layout::{LayoutMode, LayoutRects, Rect, compute_layout};
pub use session::{DensityMode, DesktopSession, PanelTab, VIEW_STEMS, WindowKey};
pub use views::shell::RootView;
