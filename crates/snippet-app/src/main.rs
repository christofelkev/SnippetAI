#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_state;
mod clipboard;
mod highlight;
mod hotkey;
mod instance;
mod tray;

use std::sync::Arc;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use snippet_core::db::Database;
use snippet_core::storage::{backup_db_if_exists, get_app_dir};
use snippet_core::ai::{generate_metadata, group_snippets};
use crate::app_state::AppState;
use crate::clipboard::copy_clean_code;
use crate::hotkey::HotkeyManager;
use crate::instance::SingleInstanceGuard;
use crate::tray::TrayAction;

slint::include_modules!();

fn theme_str_to_id(theme_str: &str) -> i32 {
    match theme_str {
        "theme-hacker-red" => 1,
        "theme-ocean-blue" => 2,
        "theme-cyberpunk" => 3,
        _ => 0,
    }
}

fn theme_id_to_str(id: i32) -> &'static str {
    match id {
        1 => "theme-hacker-red",
        2 => "theme-ocean-blue",
        3 => "theme-cyberpunk",
        _ => "theme-default",
    }
}

fn trigger_toast(mw: &MainWindow, msg: &str, is_err: bool) {
    mw.invoke_show_toast(SharedString::from(msg), is_err);
    let mw_weak = mw.as_weak();
    slint::Timer::single_shot(std::time::Duration::from_millis(2500), move || {
        if let Some(mw) = mw_weak.upgrade() {
            mw.invoke_hide_toast();
        }
    });
}

fn load_model_override(db: &Database) -> Option<String> {
    db.get_setting("ai_model_override")
        .unwrap_or_default()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn open_quickpaste_window(state: &AppState, qp: &QuickPasteWindow) {
    qp.set_search_text(SharedString::default());
    qp.set_active_index(0);
    state.update_quickpaste(qp, "");
    let _ = qp.show();
    qp.invoke_focus_search();
    crate::instance::focus_existing_instance("Quick Paste");
}

fn show_and_focus_main(mw: &MainWindow) {
    let _ = mw.show();
    crate::instance::focus_existing_instance("SnippetAI");
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1. Single Instance Guard with Window Focus
    let _instance_guard = match SingleInstanceGuard::acquire("Local\\SnippetAI_SingleInstance") {
        Some(g) => g,
        None => {
            crate::instance::focus_existing_instance("SnippetAI");
            eprintln!("SnippetAI is already running. Focused existing window.");
            return Ok(());
        }
    };

    // 2. Initialize AppDir and Database with auto-backup
    let app_dir = get_app_dir();
    if let Ok(Some(backup_path)) = backup_db_if_exists(&app_dir) {
        println!("Database backup created at {:?}", backup_path);
    }

    let db = Arc::new(Database::open(&app_dir).expect("Failed to open SQLite database"));
    let state = Arc::new(AppState::new(db.clone()));

    // 3. Create Windows
    let main_window = MainWindow::new()?;
    let quickpaste_window = QuickPasteWindow::new()?;

    // 4. Load persisted preferences
    if let Ok(Some(sidebar_w_str)) = db.get_setting("snippetai_sidebar_width") {
        if let Ok(w) = sidebar_w_str.parse::<f32>() {
            let clamped = w.clamp(160.0, 350.0);
            main_window.set_sidebar_width(clamped);
        }
    } else {
        main_window.set_sidebar_width(240.0);
    }

    if let Ok(Some(list_w_str)) = db.get_setting("snippetai_list_width") {
        if let Ok(w) = list_w_str.parse::<f32>() {
            let clamped = w.clamp(220.0, 360.0);
            main_window.set_list_width(clamped);
        }
    } else {
        main_window.set_list_width(320.0);
    }

    let current_theme_str = db.get_setting("app_theme").unwrap_or_default().unwrap_or_else(|| "theme-default".to_string());
    let current_theme_id = theme_str_to_id(&current_theme_str);
    main_window.global::<Theme>().set_theme_id(current_theme_id);
    quickpaste_window.global::<Theme>().set_theme_id(current_theme_id);
    main_window.set_current_theme(current_theme_id);
    quickpaste_window.set_current_theme(current_theme_id);
    main_window.set_setting_theme(current_theme_id);

    if let Ok(Some(prov)) = db.get_setting("ai_provider") {
        main_window.set_setting_provider(SharedString::from(prov));
    }
    if let Ok(Some(key)) = db.get_setting("ai_api_key") {
        main_window.set_setting_api_key(SharedString::from(key));
    }
    if let Ok(Some(model)) = db.get_setting("ai_model_override") {
        main_window.set_setting_model_override(SharedString::from(model));
    }
    if let Ok(Some(hk)) = db.get_setting("global_hotkey") {
        main_window.set_setting_hotkey(SharedString::from(hk));
    }

    // Select first snippet if any
    {
        let all = state.all_snippets.lock().unwrap();
        if let Some(first) = all.first() {
            *state.selected_id.lock().unwrap() = first.id.clone();
        }
    }
    state.update_ui(&main_window);
    state.update_quickpaste(&quickpaste_window, "");

    // 5. Setup MainWindow Callbacks
    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_select_group(move |group| {
            if let Some(mw) = mw_weak.upgrade() {
                *state.selected_group.lock().unwrap() = group.to_string();
                state.update_ui(&mw);
            }
        });
    }

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_select_snippet(move |id| {
            if let Some(mw) = mw_weak.upgrade() {
                *state.selected_id.lock().unwrap() = id.to_string();
                mw.set_detail_is_editing(false);
                state.update_ui(&mw);
            }
        });
    }

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_add_snippet(move || {
            if let Some(mw) = mw_weak.upgrade() {
                let current_group = state.selected_group.lock().unwrap().clone();
                let grp = if current_group.is_empty() { None } else { Some(current_group.as_str()) };
                if let Ok(snippet) = state.db.add_snippet("Untitled Snippet", "", grp, None) {
                    *state.selected_id.lock().unwrap() = snippet.id.clone();
                    state.reload_snippets();
                    mw.set_detail_is_editing(true);
                    state.update_ui(&mw);
                    trigger_toast(&mw, "New snippet created", false);
                }
            }
        });
    }

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_save_snippet(move |title, group, content, lang| {
            if let Some(mw) = mw_weak.upgrade() {
                let selected_id = state.selected_id.lock().unwrap().clone();
                if !selected_id.is_empty() {
                    let _ = state.db.update_snippet(
                        &selected_id,
                        Some(title.as_str()),
                        Some(content.as_str()),
                        Some(group.as_str()),
                        Some(lang.as_str()),
                    );
                    state.reload_snippets();

                    // Re-detect language and update syntax highlighting
                    let detected = if lang.is_empty() {
                        snippet_core::detect::detect_language(content.as_str())
                    } else {
                        lang.as_str()
                    };
                    mw.set_detail_detected_language(SharedString::from(detected));

                    let theme_id = mw.global::<Theme>().get_theme_id();
                    let code_to_highlight = if content.as_str().contains("![") {
                        snippet_core::content::strip_image_markdown(content.as_str())
                    } else {
                        content.to_string()
                    };
                    let highlighted = crate::highlight::highlight_code(&code_to_highlight, detected, theme_id);
                    mw.set_detail_highlighted_lines(ModelRc::new(VecModel::from(highlighted)));

                    // Update left list titles/previews smoothly without touching active DetailView
                    let snippets = state.all_snippets.lock().unwrap().clone();
                    let selected_group = state.selected_group.lock().unwrap().clone();
                    let search_query = state.search_query.lock().unwrap().to_lowercase();
                    let filtered: Vec<SnippetItem> = snippets
                        .iter()
                        .filter(|s| {
                            if !selected_group.is_empty() && s.group_name != selected_group {
                                return false;
                            }
                            if !search_query.is_empty() {
                                let matches_title = s.title.to_lowercase().contains(&search_query);
                                let matches_content = s.content.to_lowercase().contains(&search_query);
                                let matches_group = s.group_name.to_lowercase().contains(&search_query);
                                return matches_title || matches_content || matches_group;
                            }
                            true
                        })
                        .map(|s| {
                            let clean_preview = snippet_core::content::strip_image_markdown(&s.content);
                            let first_line = clean_preview.lines().next().unwrap_or("").to_string();
                            SnippetItem {
                                id: SharedString::from(&s.id),
                                title: SharedString::from(&s.title),
                                preview: SharedString::from(first_line),
                                group_name: SharedString::from(&s.group_name),
                                language: SharedString::from(&s.language),
                            }
                        })
                        .collect();
                    mw.set_snippets(ModelRc::new(VecModel::from(filtered)));
                }
            }
        });
    }

    // Copy snippet handler with visual feedback
    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_copy_snippet(move || {
            if let Some(mw) = mw_weak.upgrade() {
                let selected_id = state.selected_id.lock().unwrap().clone();
                if !selected_id.is_empty() {
                    let all = state.all_snippets.lock().unwrap();
                    if let Some(s) = all.iter().find(|s| s.id == selected_id) {
                        let _ = copy_clean_code(&s.content);
                        mw.set_is_copied(true);
                        trigger_toast(&mw, "Snippet copied to clipboard!", false);

                        let mw_inner = mw.as_weak();
                        slint::Timer::single_shot(std::time::Duration::from_millis(2000), move || {
                            if let Some(w) = mw_inner.upgrade() {
                                w.set_is_copied(false);
                            }
                        });
                    }
                }
            }
        });
    }

    // Delete snippet handler
    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_delete_snippet(move || {
            if let Some(mw) = mw_weak.upgrade() {
                let selected_id = state.selected_id.lock().unwrap().clone();
                if !selected_id.is_empty() {
                    let _ = state.db.delete_snippet(&selected_id);
                    *state.selected_id.lock().unwrap() = String::new();
                    state.reload_snippets();
                    {
                        let all = state.all_snippets.lock().unwrap();
                        if let Some(first) = all.first() {
                            *state.selected_id.lock().unwrap() = first.id.clone();
                        }
                    }
                    state.update_ui(&mw);
                    trigger_toast(&mw, "Snippet deleted", false);
                }
            }
        });
    }

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_delete_detail_image(move |idx| {
            if let Some(mw) = mw_weak.upgrade() {
                let selected_id = state.selected_id.lock().unwrap().clone();
                if !selected_id.is_empty() {
                    let all = state.all_snippets.lock().unwrap();
                    if let Some(active) = all.iter().find(|s| s.id == selected_id) {
                        let mut blocks = snippet_core::content::parse_content(&active.content);
                        let i = idx as usize;
                        if i < blocks.len() {
                            blocks.remove(i);
                            let new_content = snippet_core::content::blocks_to_string(&blocks);
                            drop(all);
                            let _ = state.db.update_snippet(
                                &selected_id,
                                None,
                                Some(&new_content),
                                None,
                                None,
                            );
                            state.reload_snippets();
                            state.update_ui(&mw);
                            trigger_toast(&mw, "Image removed", false);
                        }
                    }
                }
            }
        });
    }

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_edit_detail_text_body(move |new_body| {
            if let Some(mw) = mw_weak.upgrade() {
                let selected_id = state.selected_id.lock().unwrap().clone();
                if !selected_id.is_empty() {
                    let all = state.all_snippets.lock().unwrap();
                    if let Some(active) = all.iter().find(|s| s.id == selected_id) {
                        let blocks = snippet_core::content::parse_content(&active.content);
                        let mut image_markdowns = Vec::new();
                        for b in &blocks {
                            if let snippet_core::models::ContentBlock::Image { alt, url } = b {
                                image_markdowns.push(format!("![{}]({})", alt, url));
                            }
                        }
                        let mut combined = image_markdowns.join("\n\n");
                        if !new_body.trim().is_empty() {
                            if !combined.is_empty() {
                                combined.push_str("\n\n");
                            }
                            combined.push_str(new_body.as_str());
                        }
                        drop(all);
                        let _ = state.db.update_snippet(
                            &selected_id,
                            None,
                            Some(&combined),
                            None,
                            None,
                        );
                        state.reload_snippets();
                        mw.set_detail_content(SharedString::from(&combined));

                        let theme_id = mw.global::<Theme>().get_theme_id();
                        let detected = mw.get_detail_detected_language();
                        let highlighted = crate::highlight::highlight_code(new_body.as_str(), detected.as_str(), theme_id);
                        mw.set_detail_highlighted_lines(ModelRc::new(VecModel::from(highlighted)));
                    }
                }
            }
        });
    }

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_search_edited(move |query| {
            if let Some(mw) = mw_weak.upgrade() {
                *state.search_query.lock().unwrap() = query.to_string();
                let snippets = state.all_snippets.lock().unwrap().clone();
                let selected_group = state.selected_group.lock().unwrap().clone();
                let q_lower = query.to_lowercase();
                let filtered: Vec<SnippetItem> = snippets
                    .iter()
                    .filter(|s| {
                        if !selected_group.is_empty() && s.group_name != selected_group {
                            return false;
                        }
                        if !q_lower.is_empty() {
                            let matches_title = s.title.to_lowercase().contains(&q_lower);
                            let matches_content = s.content.to_lowercase().contains(&q_lower);
                            let matches_group = s.group_name.to_lowercase().contains(&q_lower);
                            return matches_title || matches_content || matches_group;
                        }
                        true
                    })
                    .map(|s| {
                        let clean_preview = snippet_core::content::strip_image_markdown(&s.content);
                        let first_line = clean_preview.lines().next().unwrap_or("").to_string();
                        SnippetItem {
                            id: SharedString::from(&s.id),
                            title: SharedString::from(&s.title),
                            preview: SharedString::from(first_line),
                            group_name: SharedString::from(&s.group_name),
                            language: SharedString::from(&s.language),
                        }
                    })
                    .collect();
                mw.set_snippets(ModelRc::new(VecModel::from(filtered)));
            }
        });
    }

    // 6. Global Hotkey setup with dynamic rebinding
    let initial_hotkey = db.get_setting("global_hotkey")
        .unwrap_or_default()
        .unwrap_or_else(|| "Ctrl+Shift+Space".to_string());
    let mut hm_opt = HotkeyManager::new().ok();
    if let Some(ref mut hm) = hm_opt {
        if let Err(e) = hm.register(&initial_hotkey) {
            eprintln!("Failed to register hotkey '{}': {}", initial_hotkey, e);
            let _ = hm.register_default();
        }
    }
    let hotkey_manager = Arc::new(std::sync::Mutex::new(hm_opt));

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        let qp_weak = quickpaste_window.as_weak();
        let hotkey_manager_clone = hotkey_manager.clone();
        main_window.on_save_settings(move |theme_id, prov, key, model, hk| {
            let theme_str = theme_id_to_str(theme_id);
            let _ = state.db.set_setting("app_theme", theme_str);
            let _ = state.db.set_setting("ai_provider", prov.as_str());
            let _ = state.db.set_setting("ai_api_key", key.as_str());
            let _ = state.db.set_setting("ai_model_override", model.as_str().trim());
            let _ = state.db.set_setting("global_hotkey", hk.as_str());

            // Dynamically rebind hotkey if changed
            if let Ok(mut hm_guard) = hotkey_manager_clone.lock() {
                if let Some(ref mut hm) = *hm_guard {
                    if let Err(e) = hm.register(hk.as_str()) {
                        eprintln!("Failed to rebind hotkey '{}': {}", hk, e);
                    }
                }
            }

            if let Some(mw) = mw_weak.upgrade() {
                mw.global::<Theme>().set_theme_id(theme_id);
                mw.set_current_theme(theme_id);
                state.update_ui(&mw);
                trigger_toast(&mw, "Settings saved!", false);
            }
            if let Some(qp) = qp_weak.upgrade() {
                qp.global::<Theme>().set_theme_id(theme_id);
                qp.set_current_theme(theme_id);
            }
        });
    }

    {
        let state = state.clone();
        main_window.on_persist_widths(move |sidebar_w, list_w| {
            let _ = state.db.set_setting("snippetai_sidebar_width", &sidebar_w.to_string());
            let _ = state.db.set_setting("snippetai_list_width", &list_w.to_string());
        });
    }

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_run_ai_grouping(move || {
            if let Some(mw) = mw_weak.upgrade() {
                mw.set_is_ai_loading(true);
                mw.set_ai_error(SharedString::default());
                let state_clone = state.clone();
                let mw_weak_inner = mw.as_weak();

                tokio::spawn(async move {
                    let prov = state_clone.db.get_setting("ai_provider").unwrap_or_default().unwrap_or_else(|| "deepseek".to_string());
                    let api_key = state_clone.db.get_setting("ai_api_key").unwrap_or_default().unwrap_or_default();
                    let model_override = load_model_override(&state_clone.db);
                    let snippets = state_clone.all_snippets.lock().unwrap().clone();

                    let result = group_snippets(&state_clone.http_client, &prov, &api_key, model_override.as_deref(), &snippets).await;
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(window) = mw_weak_inner.upgrade() {
                            window.set_is_ai_loading(false);
                            match result {
                                Ok(grouping) => {
                                    *state_clone.ai_groups_cache.lock().unwrap() = grouping.groups.clone();
                                    let previews: Vec<AIGroupPreview> = grouping.groups.iter().map(|g| {
                                        AIGroupPreview {
                                            group_name: SharedString::from(&g.group_name),
                                            reason: SharedString::from(&g.reason),
                                            snippet_titles: SharedString::from(format!("{} snippets", g.snippet_ids.len())),
                                        }
                                    }).collect();
                                    window.set_ai_suggestions(ModelRc::new(VecModel::from(previews)));
                                    trigger_toast(&window, "AI grouping suggestions ready!", false);
                                }
                                Err(err) => {
                                    window.set_ai_error(SharedString::from(&err));
                                    trigger_toast(&window, "AI grouping failed", true);
                                }
                            }
                        }
                    });
                });
            }
        });
    }

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_apply_ai_groups(move || {
            let cached = state.ai_groups_cache.lock().unwrap().clone();
            let mut pairs = Vec::new();
            for group in cached {
                for id in group.snippet_ids {
                    pairs.push((id, group.group_name.clone()));
                }
            }
            if let Ok(()) = state.db.apply_groups(&pairs) {
                state.reload_snippets();
                if let Some(mw) = mw_weak.upgrade() {
                    state.update_ui(&mw);
                    trigger_toast(&mw, "AI groups applied successfully!", false);
                }
            }
        });
    }

    {
        let state = state.clone();
        let mw_weak = main_window.as_weak();
        main_window.on_ai_autofill_snippet(move || {
            if let Some(mw) = mw_weak.upgrade() {
                let selected_id = state.selected_id.lock().unwrap().clone();
                if selected_id.is_empty() {
                    return;
                }
                let content = mw.get_detail_content().to_string();
                let clean_content = snippet_core::content::strip_image_markdown(&content);
                if clean_content.trim().is_empty() {
                    trigger_toast(&mw, "Add some code before running AI Auto-Fill", true);
                    return;
                }

                let api_key = state.db.get_setting("ai_api_key").unwrap_or_default().unwrap_or_default();
                if api_key.trim().is_empty() {
                    trigger_toast(&mw, "Set your AI API Key in Settings first", true);
                    return;
                }

                mw.set_detail_is_autofill_loading(true);
                let state_clone = state.clone();
                let mw_weak_inner = mw.as_weak();
                let target_id = selected_id.clone();

                tokio::spawn(async move {
                    let prov = state_clone.db.get_setting("ai_provider").unwrap_or_default().unwrap_or_else(|| "deepseek".to_string());
                    let model_override = load_model_override(&state_clone.db);
                    let result = generate_metadata(
                        &state_clone.http_client,
                        &prov,
                        &api_key,
                        model_override.as_deref(),
                        &clean_content,
                    ).await;

                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(window) = mw_weak_inner.upgrade() {
                            window.set_detail_is_autofill_loading(false);
                            match result {
                                Ok(meta) => {
                                    let title_opt = (!meta.title.is_empty()).then_some(meta.title.as_str());
                                    let group_opt = (!meta.group.is_empty()).then_some(meta.group.as_str());
                                    let lang_opt = (!meta.language.is_empty()).then_some(meta.language.as_str());

                                    let _ = state_clone.db.update_snippet(
                                        &target_id,
                                        title_opt,
                                        None,
                                        group_opt,
                                        lang_opt,
                                    );
                                    state_clone.reload_snippets();
                                    state_clone.update_ui(&window);
                                    trigger_toast(&window, "AI Auto-Fill updated metadata!", false);
                                }
                                Err(err) => {
                                    trigger_toast(&window, &format!("AI Auto-Fill failed: {}", err), true);
                                }
                            }
                        }
                    });
                });
            }
        });
    }

    // 7. Setup QuickPaste Window Callbacks
    {
        let state = state.clone();
        let qp_weak = quickpaste_window.as_weak();
        quickpaste_window.on_search_edited(move |q| {
            if let Some(qp) = qp_weak.upgrade() {
                state.update_quickpaste(&qp, q.as_str());
            }
        });
    }

    {
        let qp_weak = quickpaste_window.as_weak();
        quickpaste_window.on_close_window(move || {
            if let Some(qp) = qp_weak.upgrade() {
                let _ = qp.hide();
            }
        });
    }

    {
        let state = state.clone();
        let qp_weak = quickpaste_window.as_weak();
        quickpaste_window.on_choose_snippet(move |id| {
            if let Some(qp) = qp_weak.upgrade() {
                let all = state.all_snippets.lock().unwrap();
                if let Some(s) = all.iter().find(|s| s.id == id.as_str()) {
                    let _ = copy_clean_code(&s.content);
                }
                let _ = qp.hide();
            }
        });
    }

    // 8. System Tray Icon & Menu
    let tray_icon_img = main_window.global::<Theme>().get_app_icon();
    let mw_weak_tray = main_window.as_weak();
    let qp_weak_tray = quickpaste_window.as_weak();
    let state_tray = state.clone();
    let _tray_controller = match crate::tray::create_tray(tray_icon_img, move |action| {
        let mw_weak = mw_weak_tray.clone();
        let qp_weak = qp_weak_tray.clone();
        let state = state_tray.clone();
        let _ = slint::invoke_from_event_loop(move || match action {
            TrayAction::ShowMain => {
                if let Some(mw) = mw_weak.upgrade() {
                    show_and_focus_main(&mw);
                }
            }
            TrayAction::QuickPaste => {
                if let Some(qp) = qp_weak.upgrade() {
                    open_quickpaste_window(&state, &qp);
                }
            }
            TrayAction::Quit => {
                let _ = slint::quit_event_loop();
            }
        });
    }) {
        Ok(controller) => Some(controller),
        Err(err) => {
            eprintln!("Failed to initialize system tray icon: {}", err);
            None
        }
    };
    let has_tray = _tray_controller.is_some();

    // 9. Window Close Interception (Minimize to System Tray if active)
    {
        let mw_weak = main_window.as_weak();
        main_window.window().on_close_requested(move || {
            if has_tray {
                if let Some(mw) = mw_weak.upgrade() {
                    let _ = mw.hide();
                }
            } else {
                let _ = slint::quit_event_loop();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    {
        let qp_weak = quickpaste_window.as_weak();
        quickpaste_window.window().on_close_requested(move || {
            if let Some(qp) = qp_weak.upgrade() {
                let _ = qp.hide();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    // 10. Event-Driven Background Worker for Global Hotkey (0% Idle CPU)
    let qp_weak_hotkey = quickpaste_window.as_weak();
    let state_hotkey = state.clone();
    let hotkey_receiver = global_hotkey::GlobalHotKeyEvent::receiver().clone();
    std::thread::spawn(move || {
        while let Ok(event) = hotkey_receiver.recv() {
            if event.state != global_hotkey::HotKeyState::Pressed {
                continue;
            }
            let qp_weak = qp_weak_hotkey.clone();
            let state = state_hotkey.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(qp) = qp_weak.upgrade() {
                    open_quickpaste_window(&state, &qp);
                }
            });
        }
    });

    main_window.show()?;
    slint::run_event_loop_until_quit()?;
    Ok(())
}
