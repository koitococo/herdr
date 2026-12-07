use super::*;

#[test]
fn desktop_spaces_shell_hides_tab_chrome() {
    let mut snapshot = snapshot();
    snapshot.tabs.extend((2..=8).map(|number| ClientShellTab {
        tab_id: format!("tab_{number}"),
        workspace_id: "ws_1".into(),
        number,
        label: number.to_string(),
        custom_label: false,
        zoomed: false,
        focused: false,
        agent_status: AgentStatus::Idle,
    }));
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot));
    state.set_pane_surface(surface());
    state.compose(80, 20).expect("Spaces-only desktop shell");

    assert_eq!(state.snapshot.as_deref().unwrap().tabs.len(), 8);
    assert!(state.hits.tabs.is_empty());
    assert!(state.hits.new_tab.is_empty());
    assert!(state.hits.tab_scroll_left.is_empty());
    assert!(state.hits.tab_scroll_right.is_empty());
    let layout = state.layout(80, 20);
    assert!(layout.tab_bar.is_empty());
    assert_eq!(layout.pane_surface.height, 20);
}

#[test]
fn focused_workspace_change_reveals_new_workspace_in_full_sidebar() {
    let mut initial = snapshot();
    let template = initial.workspaces[0].clone();
    initial.workspaces = (1..=30)
        .map(|number| ClientShellWorkspace {
            workspace_id: format!("ws_{number}"),
            number,
            label: format!("space-{number}"),
            branch: None,
            focused: number == 1,
            ..template.clone()
        })
        .collect();

    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(initial));
    state.set_pane_surface(surface());
    state.compose(106, 20).expect("full sidebar");
    assert!(state.hits.workspace_max_scroll > 0);
    assert!(state
        .hits
        .workspaces
        .iter()
        .all(|hit| hit.workspace_id != "ws_30"));

    let mut update = state.snapshot.as_deref().expect("snapshot").clone();
    update.revision = 2;
    update.focused_workspace_id = Some("ws_30".into());
    for workspace in &mut update.workspaces {
        workspace.focused = workspace.workspace_id == "ws_30";
    }
    let mut updated_surface = surface();
    updated_surface.projection_revision = 2;
    state.set_snapshot(Box::new(update));
    state.set_pane_surface(updated_surface);
    state.compose(106, 2).expect("zero-height workspace body");
    assert!(state.reveal_focused_workspace);
    state.compose(106, 20).expect("updated full sidebar");

    assert!(state
        .hits
        .workspaces
        .iter()
        .any(|hit| hit.workspace_id == "ws_30"));
}

#[test]
fn client_owned_sidebar_dividers_resize_live() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    state.compose(106, 30).expect("expanded sidebar");
    assert!(state.hits.machines.is_empty());
    let workspace_body = state.hits.workspace_body;
    let needless_scroll =
        state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: workspace_body.x,
            row: workspace_body.y,
            modifiers: KeyModifiers::empty(),
        })]);
    assert_eq!(state.hits.workspace_max_scroll, 0);
    assert_eq!(state.workspace_scroll, 0);
    assert!(!needless_scroll.repaint);
    let width_divider = state.hits.sidebar_divider;
    state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: width_divider.x,
        row: width_divider.y + 2,
        modifiers: KeyModifiers::empty(),
    })]);
    let resize =
        state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 31,
            row: width_divider.y + 2,
            modifiers: KeyModifiers::empty(),
        })]);
    assert_eq!(state.sidebar_width, 32);
    assert!(state.sidebar_width_manual);
    assert!(resize.repaint);
    assert!(resize.resize);
    let waiting_frame = state.compose(106, 30).expect("waiting for resized surface");
    let waiting_text: String = waiting_frame
        .cells
        .iter()
        .map(|cell| cell.symbol.as_str())
        .collect();
    assert!(
        waiting_text.contains(" spaces"),
        "local sidebar must keep spaces while resizing: {waiting_text}"
    );
    assert!(!waiting_text.contains(" machines"));
    assert!(!waiting_text.contains("Select a connected machine"));
    assert!(!waiting_text.contains("LIVE"));
    assert!(waiting_frame.cursor.is_none());
    assert!(state.pane_surface.is_none());
    assert!(state.hits.panes.is_empty());
    assert!(state.hits.pane_splits.is_empty());
    assert!(state.hits.machines.is_empty());
    assert_eq!(state.hits.sidebar_divider.x, 31);
    assert_eq!(state.hits.workspaces[0].workspace_id, "ws_1");

    let next_resize =
        state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 32,
            row: width_divider.y + 2,
            modifiers: KeyModifiers::empty(),
        })]);
    assert!(next_resize.resize);
    state.compose(106, 30).expect("continued resize");
    assert_eq!(state.hits.sidebar_divider.x, 32);
    state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: 32,
        row: width_divider.y + 2,
        modifiers: KeyModifiers::empty(),
    })]);
    assert!(state.chrome_drag.is_none());

    state.set_pane_surface(surface());
    state.compose(106, 30).expect("resized sidebar");
    assert_eq!(state.hits.sidebar_section_divider, Rect::default());
}

#[test]
fn context_menus_capture_stable_targets_and_route_actions() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    state.compose(106, 20).expect("composed frame");

    let workspace = state.hits.workspaces[0].rect;
    let open_workspace_menu =
        state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: workspace.x + 2,
            row: workspace.y,
            modifiers: KeyModifiers::empty(),
        })]);
    assert!(open_workspace_menu.actions.is_empty());
    assert!(matches!(
        state.overlay,
        Some(ClientShellOverlay::ContextMenu(ClientContextMenuOverlay {
            target: ClientContextMenuTarget::Workspace { ref workspace_id, .. },
            ..
        })) if workspace_id == "ws_1"
    ));
    let workspace_items = match state.overlay.as_ref() {
        Some(ClientShellOverlay::ContextMenu(menu)) => menu.items(),
        _ => panic!("workspace context menu"),
    };
    assert!(workspace_items
        .iter()
        .any(|item| item.action == ClientContextMenuAction::NewWorktree));
    state.compose(106, 20).expect("workspace context menu");
    let rename = state.hits.context_menu_rows[0].0;
    state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rename.x + 1,
        row: rename.y,
        modifiers: KeyModifiers::empty(),
    })]);
    assert!(matches!(
        state.overlay,
        Some(ClientShellOverlay::Rename(ClientRenameOverlay {
            target: ClientRenameTarget::Workspace { ref workspace_id },
            ..
        })) if workspace_id == "ws_1"
    ));

    state.overlay = None;
    state.compose(106, 20).expect("composed frame");
    let pane = state.hits.panes[0].rect;
    state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: pane.x + 1,
        row: pane.y,
        modifiers: KeyModifiers::empty(),
    })]);
    state.compose(106, 20).expect("pane context menu");
    let split_index = match state.overlay.as_ref() {
        Some(ClientShellOverlay::ContextMenu(menu)) => menu
            .items()
            .iter()
            .position(|item| item.action == ClientContextMenuAction::SplitRight)
            .expect("split right item"),
        _ => panic!("pane context menu"),
    };
    let split = state.hits.context_menu_rows[split_index].0;
    let outcome =
        state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: split.x + 1,
            row: split.y,
            modifiers: KeyModifiers::empty(),
        })]);
    let [ClientShellAction::Endpoint { request, .. }] = &outcome.actions[..] else {
        panic!("pane split context action should use endpoint API");
    };
    assert!(matches!(
        &request.method,
        crate::api::schema::Method::PaneSplit(params)
            if params.target_pane_id.as_deref() == Some("pane_1")
                && params.direction == crate::api::schema::SplitDirection::Right
    ));
}

#[test]
fn space_pin_context_menu_toggles_only_local_chrome() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());

    for (label, expected_pins) in [("Pin Space", &["ws_1"][..]), ("Unpin Space", &[][..])] {
        state.compose(106, 20).expect("composed frame");
        let workspace = state.hits.workspaces[0].rect;
        state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Right),
            column: workspace.x + 2,
            row: workspace.y,
            modifiers: KeyModifiers::empty(),
        })]);
        let Some(ClientShellOverlay::ContextMenu(menu)) = state.overlay.as_ref() else {
            panic!("Space context menu");
        };
        let items = menu.items();
        assert_eq!(items.last().map(|item| item.label), Some(label));
        state.compose(106, 20).expect("Space context menu");
        let action = state.hits.context_menu_rows[items.len() - 1].0;
        let outcome =
            state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: action.x + 1,
                row: action.y,
                modifiers: KeyModifiers::empty(),
            })]);
        assert!(outcome.repaint);
        assert!(outcome.actions.is_empty());
        assert!(outcome.requests.is_empty());
        assert_eq!(
            state.pinned_workspace_ids_for_endpoint(&ClientEndpointId::Local),
            expected_pins
        );
    }
}

#[test]
fn space_pin_reordering_rejects_invalid_or_unchanged_drops() {
    let mut initial = snapshot();
    let template = initial.workspaces[0].clone();
    for (number, id) in [(2, "ws_2"), (3, "ws_stale"), (4, "ws_unpinned")] {
        initial.workspaces.push(ClientShellWorkspace {
            workspace_id: id.into(),
            number,
            focused: false,
            ..template.clone()
        });
    }
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(initial.clone()));
    for id in ["ws_1", "ws_2", "ws_stale"] {
        state.toggle_workspace_pin(id.into(), &mut ClientShellInput::default());
    }
    initial.revision += 1;
    initial
        .workspaces
        .retain(|workspace| workspace.workspace_id != "ws_stale");
    state.set_snapshot(Box::new(initial));

    let mut outcome = ClientShellInput::default();
    state.toggle_workspace_pin("ws_unknown".into(), &mut outcome);
    assert!(!outcome.repaint);
    for (source, before) in [
        ("ws_unpinned", Some("ws_1")),
        ("ws_1", Some("ws_unknown")),
        ("ws_1", Some("ws_unpinned")),
        ("ws_1", Some("ws_stale")),
        ("ws_stale", Some("ws_1")),
        ("ws_1", Some("ws_1")),
        ("ws_1", Some("ws_2")),
        ("ws_2", None),
    ] {
        state.move_workspace_pin(source, before, &mut outcome);
        assert!(!outcome.repaint, "{source} before {before:?}");
        assert_eq!(
            state.pinned_workspace_ids_for_endpoint(&ClientEndpointId::Local),
            ["ws_1", "ws_2", "ws_stale"]
        );
    }

    state.move_workspace_pin("ws_1", None, &mut outcome);
    assert!(outcome.repaint);
    assert_eq!(
        state.pinned_workspace_ids_for_endpoint(&ClientEndpointId::Local),
        ["ws_2", "ws_stale", "ws_1"]
    );
    assert!(outcome.actions.is_empty());
    assert!(outcome.requests.is_empty());
}

#[test]
fn global_menu_opens_from_sidebar_and_routes_client_actions() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    state.compose(106, 30).expect("shell frame");
    let launcher = state.hits.global_launcher;
    assert_ne!(launcher, Rect::default());

    let open = state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: launcher.x,
        row: launcher.y,
        modifiers: KeyModifiers::empty(),
    })]);
    assert!(open.repaint);
    let menu = state.compose(106, 30).expect("global menu");
    let text = menu
        .cells
        .chunks(menu.width as usize)
        .map(|row| {
            row.iter()
                .map(|cell| cell.symbol.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("settings"));
    assert!(text.contains("keybinds"));
    assert!(text.contains("reload config"));
    assert!(text.contains("sort spaces by name"));
    assert!(text.contains("detach"));

    let keybinds = state.hits.global_menu_rows[1].0;
    let help = state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: keybinds.x,
        row: keybinds.y,
        modifiers: KeyModifiers::empty(),
    })]);
    assert!(help.actions.is_empty());
    assert!(matches!(state.overlay, Some(ClientShellOverlay::Help(_))));

    let detach_index =
        super::super::global_menu::global_menu_items(state.snapshot.as_deref().expect("snapshot"))
            .iter()
            .position(|(_, action)| {
                *action
                    == super::super::global_menu::ClientGlobalMenuAction::Binding(
                        crate::input::KeybindAction::Detach,
                    )
            })
            .expect("detach menu item");
    state.overlay = Some(ClientShellOverlay::GlobalMenu(ClientGlobalMenuOverlay {
        highlighted: detach_index,
    }));
    let detach = state.handle_input_bytes(b"\r");
    assert!(detach.detach);
    assert!(state.overlay.is_none());
}

#[test]
fn global_menu_sorts_spaces_by_name() {
    let mut snapshot = snapshot();
    let mut zulu = snapshot.workspaces[0].clone();
    zulu.workspace_id = "ws_zulu".into();
    zulu.label = "zulu".into();
    zulu.number = 3;
    let mut alpha = snapshot.workspaces[0].clone();
    alpha.workspace_id = "ws_alpha".into();
    alpha.label = "alpha".into();
    alpha.number = 1;
    let mut bravo = snapshot.workspaces[0].clone();
    bravo.workspace_id = "ws_bravo".into();
    bravo.label = "bravo".into();
    bravo.number = 2;
    snapshot.workspaces = vec![zulu, alpha, bravo];

    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot));
    let sort_index =
        super::super::global_menu::global_menu_items(state.snapshot.as_deref().expect("snapshot"))
            .iter()
            .position(|(label, _)| *label == "sort spaces by name")
            .expect("sort menu item");

    state.toggle_global_menu();
    let mut outcome = ClientShellInput::default();
    state.activate_global_menu_item(sort_index, &mut outcome);

    let [ClientShellAction::Endpoint { request, .. }] = &outcome.actions[..] else {
        panic!("sorting should use the workspace endpoint");
    };
    assert!(matches!(
        &request.method,
        crate::api::schema::Method::WorkspaceMoveBlock(params)
            if params.workspace_ids == ["ws_alpha", "ws_bravo", "ws_zulu"]
                && params.before_workspace_id.is_none()
    ));
}

#[test]
fn global_menu_sorts_spaces_by_parent_name() {
    let mut snapshot = snapshot();
    let worktree = |key: &str, is_linked_worktree| ClientShellWorktree {
        key: key.into(),
        label: key.into(),
        is_linked_worktree,
    };
    let mut zulu = snapshot.workspaces[0].clone();
    zulu.workspace_id = "ws_zulu".into();
    zulu.label = "zulu".into();
    zulu.number = 1;
    zulu.worktree = Some(worktree("zulu-repo", false));
    let mut zulu_child = zulu.clone();
    zulu_child.workspace_id = "ws_zulu_child".into();
    zulu_child.label = "aaa-child".into();
    zulu_child.number = 2;
    zulu_child.branch = Some("worktree/aaa-child".into());
    zulu_child.worktree = Some(worktree("zulu-repo", true));
    let mut alpha = zulu.clone();
    alpha.workspace_id = "ws_alpha".into();
    alpha.label = "alpha".into();
    alpha.number = 3;
    alpha.worktree = Some(worktree("alpha-repo", false));
    let mut alpha_child = alpha.clone();
    alpha_child.workspace_id = "ws_alpha_child".into();
    alpha_child.label = "zzz-child".into();
    alpha_child.number = 4;
    alpha_child.branch = Some("worktree/zzz-child".into());
    alpha_child.worktree = Some(worktree("alpha-repo", true));
    let mut middle = snapshot.workspaces[0].clone();
    middle.workspace_id = "ws_middle".into();
    middle.label = "bravo".into();
    middle.number = 5;
    snapshot.workspaces = vec![zulu, zulu_child, alpha, alpha_child, middle];

    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot));
    let sort_index =
        super::super::global_menu::global_menu_items(state.snapshot.as_deref().expect("snapshot"))
            .iter()
            .position(|(label, _)| *label == "sort spaces by name")
            .expect("sort menu item");

    state.toggle_global_menu();
    let mut outcome = ClientShellInput::default();
    state.activate_global_menu_item(sort_index, &mut outcome);

    let [ClientShellAction::Endpoint { request, .. }] = &outcome.actions[..] else {
        panic!("sorting should use the workspace endpoint");
    };
    assert!(matches!(
        &request.method,
        crate::api::schema::Method::WorkspaceMoveBlock(params)
            if params.workspace_ids == [
                "ws_alpha",
                "ws_alpha_child",
                "ws_middle",
                "ws_zulu",
                "ws_zulu_child",
            ]
    ));
}
#[test]
fn new_tab_overlay_owns_text_cursor_and_submits_public_api_request() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    let mut open = ClientShellInput::default();
    state.record_binding(
        crate::input::KeybindMatch::Action(crate::input::KeybindAction::NewTab),
        &mut open,
    );
    assert!(open.actions.is_empty());
    let frame = state.compose(106, 20).expect("new tab overlay");
    let text = frame
        .cells
        .chunks(frame.width as usize)
        .map(|row| {
            row.iter()
                .map(|cell| cell.symbol.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("new tab"));
    assert!(text.contains("save"));
    let restored = frame.to_ratatui_buffer().expect("overlay frame");
    assert!(!restored
        .cell((26, 7))
        .expect("overlay title cell")
        .modifier
        .contains(Modifier::DIM));
    assert!(frame.cursor.as_ref().is_some_and(|cursor| cursor.visible));

    assert!(state.handle_input_bytes(b"logs").actions.is_empty());
    let create = state.handle_input_bytes(b"\r");
    let [ClientShellAction::Endpoint { request, .. }] = &create.actions[..] else {
        panic!("new tab save should use endpoint API");
    };
    assert!(matches!(
        &request.method,
        crate::api::schema::Method::TabCreate(params)
            if params.workspace_id.as_deref() == Some("ws_1")
                && params.label.as_deref() == Some("logs")
    ));
    assert!(state.overlay.is_none());
}

#[test]
fn close_confirmation_error_becomes_client_owned_overlay_and_stable_workspace_close() {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot()));
    state.set_pane_surface(surface());
    let mut close = ClientShellInput::default();
    // Exercise the server error fallback directly: last-pane keybindings now
    // confirm locally before issuing a request.
    state.push_endpoint_method(
        crate::api::schema::Method::PaneClose(crate::api::schema::PaneTarget {
            pane_id: "pane_1".into(),
        }),
        &mut close,
    );
    let [ClientShellAction::Endpoint { request, .. }] = &close.actions[..] else {
        panic!("pane close should use endpoint API");
    };
    let request_id = request.id.clone();
    assert!(
        state
            .handle_endpoint_result(
                "boot-1",
                &request_id,
                Err(ClientShellEndpointError {
                    code: Some("confirmation_required".into()),
                    message: "confirmation required".into(),
                }),
            )
            .0
    );
    let frame = state.compose(106, 20).expect("confirmation overlay");
    let text = frame
        .cells
        .chunks(frame.width as usize)
        .map(|row| {
            row.iter()
                .map(|cell| cell.symbol.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Close workspace?"));
    assert!(text.contains("1 pane"));

    let confirm = state.handle_input_bytes(b"\r");
    let [ClientShellAction::Endpoint { request, .. }] = &confirm.actions[..] else {
        panic!("confirmation should use endpoint API");
    };
    assert!(matches!(
        &request.method,
        crate::api::schema::Method::WorkspaceClose(params)
            if params.workspace_id == "ws_1" && !params.close_group
    ));
}
