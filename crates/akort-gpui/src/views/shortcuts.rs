//! Global GPUI keyboard actions, root keybindings, and Escape unwind precedence.

use gpui::{KeyBinding, actions};

pub const ROOT_KEY_CONTEXT: &str = "AkortRoot";

actions!(
    akort,
    [
        TogglePalette,
        ToggleSidebar,
        DismissTopLayer,
        SwitchTab1,
        SwitchTab2,
        SwitchTab3,
        SwitchTab4,
        SwitchTab5,
        SwitchTab6,
    ]
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DismissTarget {
    ContextMenu,
    RoutePicker,
    CommandPalette,
    ShellDropdown,
    SidebarDrawer,
}

pub fn resolve_dismiss_target(
    context_menu_open: bool,
    route_picker_open: bool,
    command_palette_open: bool,
    shell_dropdown_open: bool,
    drawer_open: bool,
) -> Option<DismissTarget> {
    if context_menu_open {
        Some(DismissTarget::ContextMenu)
    } else if route_picker_open {
        Some(DismissTarget::RoutePicker)
    } else if command_palette_open {
        Some(DismissTarget::CommandPalette)
    } else if shell_dropdown_open {
        Some(DismissTarget::ShellDropdown)
    } else if drawer_open {
        Some(DismissTarget::SidebarDrawer)
    } else {
        None
    }
}

pub fn root_keybindings() -> Vec<KeyBinding> {
    let ctx = Some(ROOT_KEY_CONTEXT);
    vec![
        KeyBinding::new("ctrl-k", TogglePalette, ctx),
        KeyBinding::new("cmd-k", TogglePalette, ctx),
        KeyBinding::new("ctrl-b", ToggleSidebar, ctx),
        KeyBinding::new("cmd-b", ToggleSidebar, ctx),
        KeyBinding::new("escape", DismissTopLayer, ctx),
        KeyBinding::new("ctrl-1", SwitchTab1, ctx),
        KeyBinding::new("cmd-1", SwitchTab1, ctx),
        KeyBinding::new("ctrl-2", SwitchTab2, ctx),
        KeyBinding::new("cmd-2", SwitchTab2, ctx),
        KeyBinding::new("ctrl-3", SwitchTab3, ctx),
        KeyBinding::new("cmd-3", SwitchTab3, ctx),
        KeyBinding::new("ctrl-4", SwitchTab4, ctx),
        KeyBinding::new("cmd-4", SwitchTab4, ctx),
        KeyBinding::new("ctrl-5", SwitchTab5, ctx),
        KeyBinding::new("cmd-5", SwitchTab5, ctx),
        KeyBinding::new("ctrl-6", SwitchTab6, ctx),
        KeyBinding::new("cmd-6", SwitchTab6, ctx),
    ]
}

pub fn register_keybindings(cx: &mut gpui::App) {
    cx.bind_keys(root_keybindings());
}

#[cfg(test)]
mod tests {
    use gpui::{Action, KeyContext, Keystroke};

    use super::*;

    #[test]
    fn root_bindings_cover_ctrl_and_cmd_without_duplicate_dispatch() {
        let bindings = root_keybindings();
        assert_eq!(bindings.len(), 17);

        let root_ctx = [KeyContext::parse(ROOT_KEY_CONTEXT).expect("valid root context")];
        let other_ctx = [KeyContext::parse("OtherView").expect("valid other context")];
        for binding in &bindings {
            let pred = binding
                .predicate()
                .expect("every root binding must be scoped to AkortRoot");
            assert!(pred.eval(&root_ctx));
            assert!(!pred.eval(&other_ctx));
        }

        let expected = [
            ("ctrl-k", TogglePalette.name()),
            ("cmd-k", TogglePalette.name()),
            ("ctrl-b", ToggleSidebar.name()),
            ("cmd-b", ToggleSidebar.name()),
            ("escape", DismissTopLayer.name()),
            ("ctrl-1", SwitchTab1.name()),
            ("cmd-1", SwitchTab1.name()),
            ("ctrl-2", SwitchTab2.name()),
            ("cmd-2", SwitchTab2.name()),
            ("ctrl-3", SwitchTab3.name()),
            ("cmd-3", SwitchTab3.name()),
            ("ctrl-4", SwitchTab4.name()),
            ("cmd-4", SwitchTab4.name()),
            ("ctrl-5", SwitchTab5.name()),
            ("cmd-5", SwitchTab5.name()),
            ("ctrl-6", SwitchTab6.name()),
            ("cmd-6", SwitchTab6.name()),
        ];

        for (stroke_src, action_name) in expected {
            let stroke = Keystroke::parse(stroke_src).expect("valid keystroke");
            let matches: Vec<&str> = bindings
                .iter()
                .filter(|b| b.match_keystrokes(std::slice::from_ref(&stroke)) == Some(false))
                .map(|b| b.action().name())
                .collect();
            assert_eq!(
                matches,
                vec![action_name],
                "keystroke `{stroke_src}` should dispatch `{action_name}` exactly once"
            );
        }
    }

    #[test]
    fn escape_precedence_unwinds_one_top_layer_at_a_time() {
        let mut context_menu = true;
        let mut route_picker = true;
        let mut palette = true;
        let mut dropdown = true;
        let mut drawer = true;

        let mut unwound = Vec::new();
        while let Some(target) =
            resolve_dismiss_target(context_menu, route_picker, palette, dropdown, drawer)
        {
            unwound.push(target);
            match target {
                DismissTarget::ContextMenu => context_menu = false,
                DismissTarget::RoutePicker => route_picker = false,
                DismissTarget::CommandPalette => palette = false,
                DismissTarget::ShellDropdown => dropdown = false,
                DismissTarget::SidebarDrawer => drawer = false,
            }
        }

        assert_eq!(
            unwound,
            vec![
                DismissTarget::ContextMenu,
                DismissTarget::RoutePicker,
                DismissTarget::CommandPalette,
                DismissTarget::ShellDropdown,
                DismissTarget::SidebarDrawer,
            ]
        );
        assert_eq!(
            resolve_dismiss_target(false, false, false, false, false),
            None
        );
    }
}
