//! Components, styled after the mockups (`design/mockups/`).

mod button;
mod card;
mod chip;
mod controls;
mod data_table;
mod dock;
mod keys;
mod modal;
mod selectable;
mod selection;
mod sidebar;
mod status;
mod status_bar;
mod tab_bar;
mod title_bar;
mod toast;

pub use button::{Button, ButtonVariant, IconButton};
pub use card::{
    EmptyState, IssueCard, KvList, QuickAction, Section, UnderlineTab, card, kv_link, kv_mono,
    kv_text, padded_card, quick_actions, soft_tone, truncate_middle, underline_tabs,
};
pub use chip::Chip;
pub use controls::{
    FilterChip, LiveIndicator, Pill, Segment, Segmented, Toggle, dropdown_button,
    dropdown_icon_button, field_frame, filter_field, problem_badge, search_field, switch_row,
    view_bar, vsep,
};
pub use data_table::{DataTable, DataTableEvent, TableDelegate, TreeNode};
pub use dock::DockHeader;
pub use keys::{Kbd, KeyHints, format_keystroke};
pub use modal::Modal;
pub use selectable::{
    CopySelectedText, SelectAllText, Selectable, clear_text_selection, copy_selected_text,
    has_text_selection, select_all_in_pressed_scope, select_all_text, selected_text,
};
pub use selection::{SelectionFrame, SelectionScope, select_all_in_scope};
pub use sidebar::{PanelHeader, SectionHeader, TreeRow};
pub use status::{ProgressBar, StatusDot, StatusPill, tone_color};
pub use status_bar::{StatusBar, StatusBarText};
pub use tab_bar::{Tab, TabBar};
pub use title_bar::{
    INLINE_MENUS_MIN_WIDTH, PickerAnchor, ProdBadge, ScopeCard, SidebarDragStrip,
    TRAFFIC_LIGHTS_WIDTH, WindowToolbar, app_menu_button, cluster_avatar, initials, place_picker,
    take_picker_anchor,
};
pub use toast::show_notification;

use gpui::App;

/// Re-exported layout helpers from gpui-component.
pub use gpui_component::{h_flex, v_flex};

pub(crate) fn init(cx: &mut App) {
    data_table::init(cx);
    selectable::init(cx);
}
