use tray_icon::{
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

pub struct TrayController {
    _tray_icon: TrayIcon,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    ShowMain,
    QuickPaste,
    Quit,
}

fn slint_image_to_tray_icon(img: slint::Image) -> Result<Icon, String> {
    let rgba_buf = img
        .to_rgba8()
        .ok_or_else(|| "Failed to convert Slint icon image to RGBA8".to_string())?;
    let width = rgba_buf.width();
    let height = rgba_buf.height();
    Icon::from_rgba(rgba_buf.as_bytes().to_vec(), width, height).map_err(|e| e.to_string())
}

pub fn create_tray<F>(icon_image: slint::Image, on_action: F) -> Result<TrayController, String>
where
    F: Fn(TrayAction) + Send + Sync + Clone + 'static,
{
    let icon = slint_image_to_tray_icon(icon_image)?;

    let show_item = MenuItem::new("Open SnippetAI", true, None);
    let quickpaste_item = MenuItem::new("Quick Paste", true, None);
    let quit_item = MenuItem::new("Quit", true, None);

    let show_id: MenuId = show_item.id().clone();
    let qp_id: MenuId = quickpaste_item.id().clone();
    let quit_id: MenuId = quit_item.id().clone();

    let menu = Menu::new();
    menu.append(&show_item).map_err(|e| e.to_string())?;
    menu.append(&quickpaste_item).map_err(|e| e.to_string())?;
    menu.append(&PredefinedMenuItem::separator())
        .map_err(|e| e.to_string())?;
    menu.append(&quit_item).map_err(|e| e.to_string())?;

    let menu_handler = on_action.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        if event.id == show_id {
            menu_handler(TrayAction::ShowMain);
        } else if event.id == qp_id {
            menu_handler(TrayAction::QuickPaste);
        } else if event.id == quit_id {
            menu_handler(TrayAction::Quit);
        }
    }));

    let click_handler = on_action;
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        let should_open = matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        );
        if should_open {
            click_handler(TrayAction::ShowMain);
        }
    }));

    let tray_icon = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("SnippetAI")
        .with_icon(icon)
        .with_menu_on_left_click(false)
        .build()
        .map_err(|e| e.to_string())?;

    Ok(TrayController {
        _tray_icon: tray_icon,
    })
}
