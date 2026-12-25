use super::{desktop_client, desktop_error};
use vibe_protocol::{
    ConversationLaunchRequest, ConversationLaunchStatusRequest, ShellLaunchRequest,
    TerminalInputRequest, TerminalInputResult, WorkspaceFileRequest, WorkspaceFiles, WorkspaceList,
    WorkspaceOperation, WorkspaceShellRequest, WorkspaceStatusRequest, WorkspaceStatusResult,
};

fn main_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() == "main" {
        Ok(())
    } else {
        Err("workspace is only available in the main window".into())
    }
}

#[tauri::command]
pub(super) async fn workspace_clipboard_read(
    window: tauri::WebviewWindow,
) -> Result<String, String> {
    main_window(&window)?;
    tauri::async_runtime::spawn_blocking(vibe_platform::read_clipboard_text)
        .await
        .map_err(|_| "clipboard is unavailable".to_owned())?
        .map_err(|_| "clipboard is unavailable".to_owned())
}

#[tauri::command]
pub(super) async fn workspace_clipboard_write(
    window: tauri::WebviewWindow,
    text: String,
) -> Result<(), String> {
    main_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || vibe_platform::write_clipboard_text(&text))
        .await
        .map_err(|_| "clipboard is unavailable".to_owned())?
        .map_err(|_| "clipboard is unavailable".to_owned())
}

#[tauri::command]
pub(super) async fn workspace_list(window: tauri::WebviewWindow) -> Result<WorkspaceList, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.list", serde_json::json!({}))
        .await
        .map_err(desktop_error)
}
#[tauri::command]
pub(super) async fn workspace_launch(
    window: tauri::WebviewWindow,
    request: ConversationLaunchRequest,
) -> Result<WorkspaceOperation, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.launch", request)
        .await
        .map_err(desktop_error)
}
#[tauri::command]
pub(super) async fn workspace_shell(
    window: tauri::WebviewWindow,
    request: WorkspaceShellRequest,
) -> Result<WorkspaceOperation, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.shell", request)
        .await
        .map_err(desktop_error)
}

#[tauri::command]
pub(super) async fn workspace_shell_launch(
    window: tauri::WebviewWindow,
    request: ShellLaunchRequest,
) -> Result<WorkspaceOperation, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.shell_launch", request)
        .await
        .map_err(desktop_error)
}
#[tauri::command]
pub(super) async fn workspace_operation(
    window: tauri::WebviewWindow,
    request: ConversationLaunchStatusRequest,
) -> Result<WorkspaceOperation, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.operation", request)
        .await
        .map_err(desktop_error)
}
#[tauri::command]
pub(super) async fn workspace_status(
    window: tauri::WebviewWindow,
    request: WorkspaceStatusRequest,
) -> Result<WorkspaceStatusResult, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.status", request)
        .await
        .map_err(desktop_error)
}
#[tauri::command]
pub(super) async fn workspace_files(
    window: tauri::WebviewWindow,
    request: WorkspaceFileRequest,
) -> Result<WorkspaceFiles, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.files", request)
        .await
        .map_err(desktop_error)
}
#[tauri::command]
pub(super) async fn workspace_open_file(
    window: tauri::WebviewWindow,
    request: WorkspaceFileRequest,
) -> Result<serde_json::Value, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call::<_, serde_json::Value>("workspace.open_file", request)
        .await
        .map_err(desktop_error)
}
#[tauri::command]
pub(super) async fn workspace_open_file_with(
    window: tauri::WebviewWindow,
    request: WorkspaceFileRequest,
) -> Result<serde_json::Value, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.open_file_with", request)
        .await
        .map_err(desktop_error)
}

#[tauri::command]
pub(super) async fn workspace_open_url(
    window: tauri::WebviewWindow,
    url: String,
) -> Result<(), String> {
    main_window(&window)?;
    vibe_platform::open_terminal_url(&url)
        .await
        .map_err(|_| "terminal link could not be opened safely".to_owned())
}

#[tauri::command]
pub(super) async fn workspace_reveal_terminal_path(
    window: tauri::WebviewWindow,
    path: String,
    working_directory: Option<String>,
) -> Result<(), String> {
    main_window(&window)?;
    vibe_platform::reveal_terminal_path(&path, working_directory.as_deref())
        .await
        .map_err(|_| "terminal path could not be shown safely".to_owned())
}

#[tauri::command]
pub(super) async fn workspace_reveal_file(
    window: tauri::WebviewWindow,
    request: WorkspaceFileRequest,
) -> Result<serde_json::Value, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.reveal_file", request)
        .await
        .map_err(desktop_error)
}

#[tauri::command]
pub(super) async fn workspace_input(
    window: tauri::WebviewWindow,
    request: TerminalInputRequest,
) -> Result<TerminalInputResult, String> {
    main_window(&window)?;
    if let vibe_protocol::HostInputKind::Text { text } = &request.input
        && (text.is_empty() || text.len() > 16 * 1024 || text.contains('\0'))
    {
        return Err("terminal input is invalid".into());
    }
    desktop_client()
        .await?
        .terminal_input(request)
        .await
        .map_err(desktop_error)
}

/// ADR0428: only one system directory picker for workspace roots at a time.
static ROOT_PICKER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tauri::command]
pub(super) async fn workspace_roots_list(
    window: tauri::WebviewWindow,
) -> Result<vibe_protocol::WorkspaceRoots, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.roots.list", serde_json::json!({}))
        .await
        .map_err(desktop_error)
}

/// ADR0428: the path comes only from the system picker opened here; the Web cannot submit one.
#[tauri::command]
pub(super) async fn workspace_roots_choose(
    window: tauri::WebviewWindow,
) -> Result<Option<vibe_protocol::WorkspaceRootAddResult>, String> {
    main_window(&window)?;
    let _choosing = ROOT_PICKER
        .try_lock()
        .map_err(|_| "directory selection is already active".to_owned())?;
    let Some(path) = vibe_platform::choose_project_directory(crate::current_locale())
        .await
        .map_err(|_| "directory selection failed".to_owned())?
    else {
        return Ok(None);
    };
    desktop_client()
        .await?
        .call(
            "workspace.roots.add",
            vibe_protocol::WorkspaceRootAddRequest {
                source: vibe_protocol::WorkspaceRootSource::Directory { path },
            },
        )
        .await
        .map(Some)
        .map_err(desktop_error)
}

/// ADR0428: add the verified directory of an existing session or terminal target.
#[tauri::command]
pub(super) async fn workspace_roots_add_target(
    window: tauri::WebviewWindow,
    target: vibe_protocol::WorkspaceTarget,
) -> Result<vibe_protocol::WorkspaceRootAddResult, String> {
    main_window(&window)?;
    if matches!(target, vibe_protocol::WorkspaceTarget::Root { .. }) {
        return Err("a workspace root cannot be added from a root".into());
    }
    desktop_client()
        .await?
        .call(
            "workspace.roots.add",
            vibe_protocol::WorkspaceRootAddRequest {
                source: vibe_protocol::WorkspaceRootSource::Target { target },
            },
        )
        .await
        .map_err(desktop_error)
}

#[tauri::command]
pub(super) async fn workspace_roots_remove(
    window: tauri::WebviewWindow,
    root_id: vibe_protocol::WorkspaceRootId,
) -> Result<vibe_protocol::WorkspaceRootRemoveResult, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call(
            "workspace.roots.remove",
            vibe_protocol::WorkspaceRootRemoveRequest { root_id },
        )
        .await
        .map_err(desktop_error)
}

/// ADR0429: read-only content for the built-in viewer; the Service accepts only root targets.
#[tauri::command]
pub(super) async fn workspace_read_file(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceReadFileRequest,
) -> Result<vibe_protocol::WorkspaceFileChunk, String> {
    main_window(&window)?;
    desktop_client()
        .await?
        .call("workspace.read_file", request)
        .await
        .map_err(desktop_error)
}

/// ADR0430: write-side workspace commands report the Service error code so the Web can tell
/// "already exists" or "changed on disk" apart from other failures.
#[derive(Debug, serde::Serialize)]
pub(super) struct WorkspaceCommandError {
    code: &'static str,
    message: String,
}

pub(super) fn coded_error(error: super::ServiceClientError) -> WorkspaceCommandError {
    use vibe_protocol::ErrorCode as C;
    let code = match &error {
        super::ServiceClientError::Remote(remote) => match remote.code {
            C::InvalidRequest => "invalid_request",
            C::Conflict => "conflict",
            C::StaleTarget => "stale_target",
            C::NotFound => "not_found",
            C::Forbidden | C::Unauthorized => "forbidden",
            C::CapacityExceeded => "capacity_exceeded",
            C::OutcomeUnknown => "outcome_unknown",
            _ => "unavailable",
        },
        _ => "unreachable",
    };
    WorkspaceCommandError {
        code,
        message: desktop_error(error),
    }
}

pub(super) fn not_main(message: String) -> WorkspaceCommandError {
    WorkspaceCommandError {
        code: "forbidden",
        message,
    }
}

pub(super) fn unreachable(message: String) -> WorkspaceCommandError {
    WorkspaceCommandError {
        code: "unreachable",
        message,
    }
}

#[tauri::command]
pub(super) async fn workspace_create_entry(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceCreateEntryRequest,
) -> Result<vibe_protocol::WorkspaceCreateEntryResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.create_entry", request)
        .await
        .map_err(coded_error)
}

#[tauri::command]
pub(super) async fn workspace_write_file(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceWriteFileRequest,
) -> Result<vibe_protocol::WorkspaceWriteFileResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.write_file", request)
        .await
        .map_err(coded_error)
}

#[tauri::command]
pub(super) async fn workspace_file_stat(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceFileStatRequest,
) -> Result<vibe_protocol::WorkspaceFileStat, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.file_stat", request)
        .await
        .map_err(coded_error)
}

/// ADR0462 (M12-T17): format text via local project/system formatter.
#[tauri::command]
pub(super) async fn workspace_format_file(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceFormatFileRequest,
) -> Result<vibe_protocol::WorkspaceFormatFileResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.format_file", request)
        .await
        .map_err(coded_error)
}

/// ADR0462 (M12-T18): read one line window from a large file.
#[tauri::command]
pub(super) async fn workspace_read_file_window(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceReadFileWindowRequest,
) -> Result<vibe_protocol::WorkspaceFileWindow, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.read_file_window", request)
        .await
        .map_err(coded_error)
}

/// ADR0462 (M12-T18): stream-search lines of a large file.
#[tauri::command]
pub(super) async fn workspace_search_file_lines(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceSearchFileLinesRequest,
) -> Result<vibe_protocol::WorkspaceSearchFileLinesResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.search_file_lines", request)
        .await
        .map_err(coded_error)
}

/// ADR0449: file names of one workspace root for quick open.
#[tauri::command]
pub(super) async fn workspace_find_files(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceFindFilesRequest,
) -> Result<vibe_protocol::WorkspaceFoundFiles, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.find_files", request)
        .await
        .map_err(coded_error)
}

/// ADR0451: matching lines of the text files of one workspace root.
#[tauri::command]
pub(super) async fn workspace_search_text(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceSearchTextRequest,
) -> Result<vibe_protocol::WorkspaceTextMatches, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.search_text", request)
        .await
        .map_err(coded_error)
}

/// ADR0461 (M12-T08): atomic text replace across explicit files of one workspace root.
#[tauri::command]
pub(super) async fn workspace_replace_text(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceReplaceTextRequest,
) -> Result<vibe_protocol::WorkspaceReplaceTextResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.replace_text", request)
        .await
        .map_err(coded_error)
}

/// ADR0461 (M12-T08): restore files from a single-step replace undo snapshot.
#[tauri::command]
pub(super) async fn workspace_undo_replace(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceUndoReplaceRequest,
) -> Result<vibe_protocol::WorkspaceUndoReplaceResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.undo_replace", request)
        .await
        .map_err(coded_error)
}

/// ADR0448: modification markers for visible folders and files of one workspace root.
#[tauri::command]
pub(super) async fn workspace_path_stamps(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspacePathStampsRequest,
) -> Result<vibe_protocol::WorkspacePathStamps, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.path_stamps", request)
        .await
        .map_err(coded_error)
}

/// ADR0444: move an entry below a workspace root to the system Trash/Recycle Bin.
#[tauri::command]
pub(super) async fn workspace_delete_entry(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceDeleteEntryRequest,
) -> Result<vibe_protocol::WorkspaceEntryChangeResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.delete_entry", request)
        .await
        .map_err(coded_error)
}

/// ADR0444: rename an entry below a workspace root within its folder.
#[tauri::command]
pub(super) async fn workspace_rename_entry(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceRenameEntryRequest,
) -> Result<vibe_protocol::WorkspaceEntryChangeResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.rename_entry", request)
        .await
        .map_err(coded_error)
}

/// ADR0461 (M12-T12): move an entry to another folder below the same workspace root.
#[tauri::command]
pub(super) async fn workspace_move_entry(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceMoveEntryRequest,
) -> Result<vibe_protocol::WorkspaceEntryChangeResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.move_entry", request)
        .await
        .map_err(coded_error)
}

/// ADR0461 (M12-T12): copy an entry to a folder below the same workspace root.
#[tauri::command]
pub(super) async fn workspace_copy_entry(
    window: tauri::WebviewWindow,
    request: vibe_protocol::WorkspaceCopyEntryRequest,
) -> Result<vibe_protocol::WorkspaceEntryChangeResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("workspace.copy_entry", request)
        .await
        .map_err(coded_error)
}

/// ADR0439: scratch texts kept by the Service in its application directory.
#[tauri::command]
pub(super) async fn scratch_list(
    window: tauri::WebviewWindow,
) -> Result<vibe_protocol::ScratchList, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("scratch.list", serde_json::json!({}))
        .await
        .map_err(coded_error)
}

#[tauri::command]
pub(super) async fn scratch_read(
    window: tauri::WebviewWindow,
    request: vibe_protocol::ScratchRequest,
) -> Result<vibe_protocol::ScratchContent, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("scratch.read", request)
        .await
        .map_err(coded_error)
}

#[tauri::command]
pub(super) async fn scratch_write(
    window: tauri::WebviewWindow,
    request: vibe_protocol::ScratchWriteRequest,
) -> Result<vibe_protocol::ScratchWriteResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("scratch.write", request)
        .await
        .map_err(coded_error)
}

#[tauri::command]
pub(super) async fn scratch_delete(
    window: tauri::WebviewWindow,
    request: vibe_protocol::ScratchRequest,
) -> Result<vibe_protocol::ScratchDeleteResult, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    desktop_client()
        .await
        .map_err(unreachable)?
        .call("scratch.delete", request)
        .await
        .map_err(coded_error)
}

static SAVE_PICKER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// ADR0439: "save as" — the path comes only from the system save panel opened here; the Web
/// supplies the text and a suggested name. Cancelling returns `None`.
#[tauri::command]
pub(super) async fn workspace_save_as(
    window: tauri::WebviewWindow,
    suggested_name: String,
    content_base64: String,
) -> Result<Option<vibe_protocol::WorkspaceSaveAsResult>, WorkspaceCommandError> {
    main_window(&window).map_err(not_main)?;
    let _choosing = SAVE_PICKER.try_lock().map_err(|_| WorkspaceCommandError {
        code: "conflict",
        message: "save panel is already open".into(),
    })?;
    let Some(path) = vibe_platform::choose_save_path(crate::current_locale(), &suggested_name)
        .await
        .map_err(|_| WorkspaceCommandError {
            code: "unavailable",
            message: "save panel failed".into(),
        })?
    else {
        return Ok(None);
    };
    desktop_client()
        .await
        .map_err(unreachable)?
        .call(
            "workspace.save_as",
            vibe_protocol::WorkspaceSaveAsRequest {
                path,
                content_base64,
            },
        )
        .await
        .map(Some)
        .map_err(coded_error)
}

/// ADR0442/ADR0459: "Save As…" in the system menu bar (macOS "File" menu); clicks go to the main
/// window, which saves the focused scratch text or file through `workspace_save_as`. Keyboard
/// binding is owned by the customizable Web shortcut registry, and "Close Window" moves to
/// Cmd+Shift+W so Cmd+W closes the active workbench tab.
pub(super) const SAVE_AS_MENU_ID: &str = "vibe.save_as";
pub(super) const CLOSE_WINDOW_MENU_ID: &str = "vibe.close_window";
pub(super) const SAVE_AS_EVENT: &str = "vibe://menu-save-as";

/// ADR0443: the "Save As…" item and where it goes; it is in the File menu only while a text
/// editor in the main window has focus.
#[cfg(target_os = "macos")]
pub(super) struct SaveAsMenu {
    file: tauri::menu::Submenu<tauri::Wry>,
    item: tauri::menu::MenuItem<tauri::Wry>,
    separator: tauri::menu::PredefinedMenuItem<tauri::Wry>,
    shown: std::sync::Mutex<bool>,
}

#[cfg(target_os = "macos")]
pub(super) fn install_save_as_menu(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::Manager as _;
    use tauri::menu::{Menu, MenuItem, MenuItemKind, PredefinedMenuItem, Submenu};
    let menu = Menu::default(app)?;
    let label = format!(
        "{}…",
        vibe_i18n::platform::save_text_as(crate::current_locale())
    );
    let item = MenuItem::with_id(app, SAVE_AS_MENU_ID, label, true, None::<&str>)?;
    let close_window = MenuItem::with_id(
        app,
        CLOSE_WINDOW_MENU_ID,
        "Close Window",
        true,
        Some("CmdOrCtrl+Shift+W"),
    )?;
    let file = menu.items()?.into_iter().find_map(|kind| match kind {
        MenuItemKind::Submenu(submenu) if submenu.text().is_ok_and(|text| text == "File") => {
            Some(submenu)
        }
        _ => None,
    });
    let file = if let Some(file) = file {
        for existing in file.items()? {
            if let MenuItemKind::Predefined(predefined) = existing
                && predefined
                    .text()
                    .is_ok_and(|text| text.eq_ignore_ascii_case("Close Window"))
            {
                let _ = file.remove(&predefined);
            }
        }
        file.append(&close_window)?;
        file
    } else {
        let file = Submenu::with_items(app, "File", true, &[&close_window])?;
        menu.insert(&file, 1)?;
        file
    };
    app.set_menu(menu)?;
    app.manage(SaveAsMenu {
        file,
        item,
        separator: PredefinedMenuItem::separator(app)?,
        shown: std::sync::Mutex::new(false),
    });
    Ok(())
}

/// ADR0443: the Web reports whether a text editor has focus; the item is added or removed so the
/// menu (and ⇧⌘S) offers "Save As…" only then. Other platforms have no app menu bar.
#[tauri::command]
pub(super) async fn menu_save_as_available(
    window: tauri::WebviewWindow,
    available: bool,
) -> Result<(), String> {
    main_window(&window)?;
    #[cfg(target_os = "macos")]
    {
        use tauri::Manager as _;
        let Some(menu) = window.app_handle().try_state::<SaveAsMenu>() else {
            return Ok(());
        };
        let mut shown = menu
            .shown
            .lock()
            .map_err(|_| "menu state unavailable".to_owned())?;
        if *shown == available {
            return Ok(());
        }
        let changed = if available {
            menu.file.prepend_items(&[&menu.item, &menu.separator])
        } else {
            menu.file
                .remove(&menu.item)
                .and_then(|()| menu.file.remove(&menu.separator))
        };
        changed.map_err(|_| "menu update failed".to_owned())?;
        *shown = available;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = available;
    Ok(())
}

pub(super) fn forward_menu_event(app: &tauri::AppHandle, event: &tauri::menu::MenuEvent) {
    use tauri::{Emitter as _, Manager as _};
    if event.id() == SAVE_AS_MENU_ID
        && let Some(window) = app.get_webview_window("main")
    {
        let _ = window.emit(SAVE_AS_EVENT, ());
    } else if event.id() == CLOSE_WINDOW_MENU_ID {
        let target = app
            .webview_windows()
            .into_values()
            .find(|window| window.is_focused().unwrap_or(false))
            .or_else(|| app.get_webview_window("main"));
        if let Some(window) = target {
            let _ = window.close();
        }
    }
}

/// ADR0431: whether the main window holds unsaved workspace edits. Closing it then asks the
/// Web to confirm instead of discarding them silently.
static UNSAVED_EDITS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(super) const UNSAVED_CLOSE_EVENT: &str = "vibe://workspace-unsaved-close";

#[tauri::command]
pub(super) async fn workspace_set_unsaved(
    window: tauri::WebviewWindow,
    unsaved: bool,
) -> Result<(), String> {
    main_window(&window)?;
    UNSAVED_EDITS.store(unsaved, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

/// Closes the main window after the user chose to discard unsaved edits.
#[tauri::command]
pub(super) async fn workspace_close_discarding(window: tauri::WebviewWindow) -> Result<(), String> {
    main_window(&window)?;
    UNSAVED_EDITS.store(false, std::sync::atomic::Ordering::SeqCst);
    window
        .close()
        .map_err(|_| "window could not be closed".to_owned())
}

pub(super) fn has_unsaved_edits() -> bool {
    UNSAVED_EDITS.load(std::sync::atomic::Ordering::SeqCst)
}

/// Window-event hook: hold a main-window close while edits are unsaved and let the Web ask.
pub(super) fn hold_close_with_unsaved_edits(window: &tauri::Window, event: &tauri::WindowEvent) {
    use tauri::Emitter as _;
    if let tauri::WindowEvent::CloseRequested { api, .. } = event
        && window.label() == "main"
        && UNSAVED_EDITS.load(std::sync::atomic::Ordering::SeqCst)
    {
        api.prevent_close();
        let _ = window.emit(UNSAVED_CLOSE_EVENT, ());
    }
}
