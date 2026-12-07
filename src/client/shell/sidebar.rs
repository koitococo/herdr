use super::*;
use ratatui::{
    text::Line,
    widgets::{Paragraph, Widget},
};

fn workspace_selection_background(palette: &Palette) -> ratatui::style::Color {
    if palette.selection_bg == ratatui::style::Color::Reset {
        palette.active_row_bg
    } else {
        palette.selection_bg
    }
}

pub(in crate::client::shell) fn workspace_active_background(
    palette: &Palette,
    navigating: bool,
) -> ratatui::style::Color {
    // The fallback cursor shares the active-row color; only fill the cursor while navigating.
    if navigating && palette.selection_bg == ratatui::style::Color::Reset {
        palette.sidebar_bg
    } else {
        palette.active_row_bg
    }
}

const WORKSPACE_FOOTER_ROWS: u16 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::client::shell) struct DesktopSidebarGeometry {
    pub(in crate::client::shell) content: Rect,
    pub(in crate::client::shell) workspace_body: Rect,
    pub(in crate::client::shell) footer: Rect,
    pub(in crate::client::shell) toggle: Rect,
    pub(in crate::client::shell) new_workspace: Rect,
    pub(in crate::client::shell) global_launcher: Rect,
}

pub(in crate::client::shell) fn desktop_sidebar_geometry(
    area: Rect,
    menu_attention: bool,
    new_label: &str,
) -> DesktopSidebarGeometry {
    let content = Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height);
    let toggle = if area.width > 1 && area.height > 0 {
        Rect::new(
            area.right().saturating_sub(2),
            area.bottom().saturating_sub(1),
            1,
            1,
        )
    } else {
        Rect::default()
    };
    let footer = if content.width == 0
        || content.height < WORKSPACE_HEADER_ROWS + WORKSPACE_FOOTER_ROWS + 1
    {
        Rect::default()
    } else {
        Rect::new(
            content.x,
            content.bottom().saturating_sub(WORKSPACE_FOOTER_ROWS + 1),
            content.width,
            WORKSPACE_FOOTER_ROWS,
        )
    };
    let workspace_body = if footer.is_empty() {
        Rect::default()
    } else {
        let body_y = content.y.saturating_add(WORKSPACE_HEADER_ROWS);
        Rect::new(
            content.x,
            body_y,
            content.width,
            footer.y.saturating_sub(body_y),
        )
    };

    let controls_right = toggle.x.min(content.right());
    let available_width = controls_right.saturating_sub(content.x);
    let desired_new_width = super::render::display_width(new_label)
        .max(1)
        .min(available_width);
    let desired_menu_width = if menu_attention { 6 } else { 4 };
    // Keep the menu control anchored before allocating the (possibly long)
    // endpoint/workspace label. The label is the item that may be truncated.
    let menu_width = desired_menu_width.min(available_width);
    let menu_x = controls_right.saturating_sub(menu_width);
    let new_width = desired_new_width.min(menu_x.saturating_sub(content.x));
    let new_workspace = if new_width > 0 && !footer.is_empty() {
        Rect::new(footer.x, footer.y, new_width, footer.height)
    } else {
        Rect::default()
    };
    let global_launcher = if menu_width > 0 && !footer.is_empty() {
        Rect::new(menu_x, footer.y, menu_width, footer.height)
    } else {
        Rect::default()
    };

    DesktopSidebarGeometry {
        content,
        workspace_body,
        footer,
        toggle,
        new_workspace,
        global_launcher,
    }
}

pub(in crate::client::shell) fn collapsed_workspace_area(area: Rect) -> Rect {
    let content = Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height);
    Rect::new(
        content.x,
        content.y,
        content.width,
        content.height.saturating_sub(1),
    )
}

pub(crate) fn render_collapsed_sidebar(
    buffer: &mut Buffer,
    area: Rect,
    snapshot: &ClientShellSnapshot,
    config: &ClientShellConfig,
    selected_workspace_id: Option<&str>,
    pinned_ids: &[String],
    hits: &mut ShellHitMap,
) {
    let palette = &config.palette;
    let selection_background = workspace_selection_background(palette);
    let active_background = workspace_active_background(palette, selected_workspace_id.is_some());
    render_sidebar_background(buffer, area, palette);
    let workspace_area = collapsed_workspace_area(area);
    for (index, entry) in compact_workspace_entries(snapshot, pinned_ids)
        .take(workspace_area.height as usize)
        .enumerate()
    {
        let workspace = &snapshot.workspaces[entry.index];
        let rect = Rect::new(
            workspace_area.x,
            workspace_area.y + index as u16,
            workspace_area.width,
            1,
        );
        let selected = selected_workspace_id == Some(workspace.workspace_id.as_str());
        if selected {
            buffer.set_style(rect, Style::default().bg(selection_background));
        } else if workspace.focused {
            buffer.set_style(rect, Style::default().bg(active_background));
        }
        let number_style = if selected {
            Style::default()
                .fg(palette.overlay1)
                .bg(selection_background)
        } else if workspace.focused {
            Style::default().fg(palette.text).bg(active_background)
        } else {
            Style::default().fg(palette.overlay0)
        };
        let (number, number_width) = if entry.pinned {
            let number = format!("{}↑", index + 1);
            let width = super::render::display_width(&number).min(rect.width);
            (number, width)
        } else {
            (format!("{:<2}", index + 1), rect.width.min(2))
        };
        put_text(buffer, rect.x, rect.y, number_width, &number, number_style);
        let status = workspace.agent_status;
        put_text(
            buffer,
            rect.x.saturating_add(number_width),
            rect.y,
            rect.width.saturating_sub(number_width),
            status_icon(status, config.status_indicators),
            Style::default().fg(status_color(status, palette)),
        );
        hits.workspaces.push(WorkspaceHit {
            rect,
            endpoint_id: ClientEndpointId::Local,
            workspace_id: workspace.workspace_id.clone(),
            indented: false,
            group_toggle: None,
        });
    }

    // Desktop collapsed mode keeps only the compact Spaces list. The agent
    // detail panel is intentionally not part of the Spaces-only shell.
    hits.sidebar_toggle = if area.is_empty() || workspace_area.width == 0 {
        Rect::default()
    } else {
        Rect::new(
            workspace_area.x + workspace_area.width / 2,
            area.bottom().saturating_sub(1),
            1,
            1,
        )
    };
    put_text(
        buffer,
        hits.sidebar_toggle.x,
        hits.sidebar_toggle.y,
        hits.sidebar_toggle.width,
        "»",
        if super::super::global_menu::global_menu_attention(snapshot) {
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette.overlay0)
        },
    );
}

pub(crate) fn render_sidebar(
    buffer: &mut Buffer,
    area: Rect,
    snapshot: &ClientShellSnapshot,
    config: &ClientShellConfig,
    state: &mut ShellRenderState<'_>,
    hits: &mut ShellHitMap,
) {
    let palette = &config.palette;
    render_sidebar_background(buffer, area, palette);
    hits.sidebar_divider = if area.is_empty() {
        Rect::default()
    } else {
        Rect::new(area.right().saturating_sub(1), area.y, 1, area.height)
    };
    let attention = super::super::global_menu::global_menu_attention(snapshot);
    let geometry = desktop_sidebar_geometry(area, attention, " new");
    let workspace_area = geometry.content;
    hits.sidebar_section_divider = Rect::default();
    put_text(
        buffer,
        workspace_area.x,
        workspace_area.y,
        workspace_area.width,
        " spaces",
        Style::default()
            .fg(palette.overlay0)
            .add_modifier(Modifier::BOLD),
    );

    let pinned_ids = state.pinned_workspace_ids_for_endpoint(state.active_endpoint_id);
    let entries = workspace_entries_with_pins(snapshot, state.collapsed_groups, pinned_ids);
    let body = geometry.workspace_body;
    hits.workspace_body = body;
    let row_heights = entries
        .iter()
        .map(|entry| {
            snapshot
                .workspaces
                .get(entry.index)
                .map(|workspace| {
                    workspace_rows(
                        workspace,
                        displayed_workspace_status(
                            snapshot,
                            workspace,
                            entry,
                            state.collapsed_groups,
                            pinned_ids,
                        ),
                        entry.indented,
                        &config.spaces,
                    )
                    .len()
                    .max(1)
                    .min(u16::MAX as usize) as u16
                })
                .unwrap_or(1)
        })
        .collect::<Vec<_>>();
    let gaps = entries
        .iter()
        .enumerate()
        .map(|(index, _)| {
            entries
                .get(index + 1)
                .map_or(0, |next| u16::from(!next.indented) * config.spaces.row_gap)
        })
        .collect::<Vec<_>>();
    let mut metrics = super::scroll::list_scroll_metrics(
        &row_heights,
        &gaps,
        body.height,
        *state.workspace_scroll,
    );
    if !body.is_empty() && std::mem::take(state.reveal_focused_workspace) {
        if let Some(target) = entries
            .iter()
            .position(|entry| snapshot.workspaces[entry.index].focused)
        {
            *state.workspace_scroll = super::scroll::list_scroll_start_to_reveal(
                &row_heights,
                &gaps,
                body.height,
                *state.workspace_scroll,
                target,
            );
            metrics = super::scroll::list_scroll_metrics(
                &row_heights,
                &gaps,
                body.height,
                *state.workspace_scroll,
            );
        }
    }
    hits.workspace_max_scroll = metrics.max_offset_from_bottom;
    hits.workspace_scroll_metrics = Some(metrics);
    *state.workspace_scroll = metrics
        .max_offset_from_bottom
        .saturating_sub(metrics.offset_from_bottom);
    let show_scrollbar = metrics.max_offset_from_bottom > 0 && body.width > 1;
    let content_width = body.width.saturating_sub(u16::from(show_scrollbar));
    let mut y = body.y;
    for (entry_position, entry) in entries.iter().enumerate().skip(*state.workspace_scroll) {
        let Some(workspace) = snapshot.workspaces.get(entry.index) else {
            continue;
        };
        let status = displayed_workspace_status(
            snapshot,
            workspace,
            entry,
            state.collapsed_groups,
            pinned_ids,
        );
        let rows = workspace_rows(workspace, status, entry.indented, &config.spaces);
        let row_height = (rows.len().max(1).min(u16::MAX as usize) as u16).min(body.height);
        if y.saturating_add(row_height) > body.bottom() {
            break;
        }
        let rect = Rect::new(body.x, y, content_width, row_height);
        let selected = state.selected_workspace_id.is_some_and(|target| {
            target.matches(state.active_endpoint_id, &workspace.workspace_id)
        });
        let dragged = state.dragged_workspace_id == Some(workspace.workspace_id.as_str());
        if selected {
            buffer.set_style(rect, Style::default().bg(palette.selection_bg));
        } else if dragged {
            buffer.set_style(rect, Style::default().bg(palette.surface1));
        } else if workspace.focused {
            buffer.set_style(rect, Style::default().bg(palette.active_row_bg));
        }
        render_workspace_rows(
            buffer,
            rect,
            status,
            config.status_indicators,
            entry,
            rows,
            workspace.focused,
            selected,
            state.selected_workspace_id.is_some(),
            dragged,
            palette,
        );
        let group_toggle = render_workspace_decoration(
            buffer,
            rect,
            snapshot,
            entry,
            state.collapsed_groups,
            pinned_ids,
            palette,
        );
        hits.workspaces.push(WorkspaceHit {
            rect,
            endpoint_id: ClientEndpointId::Local,
            workspace_id: workspace.workspace_id.clone(),
            indented: entry.indented,
            group_toggle,
        });
        let gap = entries
            .get(entry_position + 1)
            .map_or(0, |next| u16::from(!next.indented) * config.spaces.row_gap);
        y = y.saturating_add(row_height + gap);
    }

    if show_scrollbar {
        let track = Rect::new(body.right().saturating_sub(1), body.y, 1, body.height);
        hits.workspace_scrollbar = track;
        super::scroll::render_list_scrollbar(buffer, track, metrics, palette);
    }

    if let Some(row) = state
        .workspace_drop_indicator_row
        .filter(|row| *row >= body.y && *row < body.bottom())
    {
        put_text(
            buffer,
            body.x,
            row,
            content_width,
            &"─".repeat(content_width as usize),
            Style::default().fg(palette.accent),
        );
    }

    if config.mouse_capture && !geometry.footer.is_empty() {
        hits.new_workspace = geometry.new_workspace;
        if !geometry.new_workspace.is_empty() {
            put_text(
                buffer,
                geometry.new_workspace.x,
                geometry.new_workspace.y,
                geometry.new_workspace.width,
                " new",
                Style::default().fg(palette.overlay0),
            );
        }
        hits.global_launcher = geometry.global_launcher;
        if !geometry.global_launcher.is_empty() {
            put_text(
                buffer,
                geometry.global_launcher.x,
                geometry.global_launcher.y,
                geometry.global_launcher.width,
                if attention { "● menu" } else { "menu" },
                Style::default().fg(if attention {
                    palette.accent
                } else {
                    palette.overlay0
                }),
            );
        }
    }

    // Desktop is Spaces-only: the agent detail panel remains available to
    // mobile/navigation projections but is not rendered in this sidebar.

    hits.sidebar_toggle = geometry.toggle;
    put_text(
        buffer,
        hits.sidebar_toggle.x,
        hits.sidebar_toggle.y,
        hits.sidebar_toggle.width,
        "«",
        Style::default().fg(palette.overlay0),
    );
}

pub(crate) fn workspace_entries(
    snapshot: &ClientShellSnapshot,
    collapsed_groups: &HashSet<String>,
) -> Vec<WorkspaceEntry> {
    workspace_entries_with_pins(snapshot, collapsed_groups, &[])
}

fn project_workspace_pins<'a>(
    snapshot: &ClientShellSnapshot,
    pinned_ids: &'a [String],
) -> (HashMap<&'a str, Option<usize>>, Vec<WorkspaceEntry>) {
    let mut pins = pinned_ids
        .iter()
        .map(|id| (id.as_str(), None))
        .collect::<HashMap<_, _>>();
    if pins.is_empty() {
        return (pins, Vec::new());
    }
    for (index, workspace) in snapshot.workspaces.iter().enumerate() {
        if let Some(pin) = pins.get_mut(workspace.workspace_id.as_str()) {
            *pin = Some(index);
        }
    }
    let entries = pinned_ids
        .iter()
        .filter_map(|id| {
            Some(WorkspaceEntry {
                index: pins.get_mut(id.as_str())?.take()?,
                indented: false,
                last_child: false,
                pinned: true,
            })
        })
        .collect();
    (pins, entries)
}

pub(in crate::client::shell) fn compact_workspace_entries<'a>(
    snapshot: &'a ClientShellSnapshot,
    pinned_ids: &'a [String],
) -> impl Iterator<Item = WorkspaceEntry> + 'a {
    let (pins, entries) = project_workspace_pins(snapshot, pinned_ids);
    entries
        .into_iter()
        .chain(
            snapshot
                .workspaces
                .iter()
                .enumerate()
                .filter_map(move |(index, workspace)| {
                    (!pins.contains_key(workspace.workspace_id.as_str())).then_some(
                        WorkspaceEntry {
                            index,
                            indented: false,
                            last_child: false,
                            pinned: false,
                        },
                    )
                }),
        )
}

pub(in crate::client::shell) fn workspace_entries_with_pins(
    snapshot: &ClientShellSnapshot,
    collapsed_groups: &HashSet<String>,
    pinned_ids: &[String],
) -> Vec<WorkspaceEntry> {
    let (pins, mut entries) = project_workspace_pins(snapshot, pinned_ids);
    let unpinned = || {
        snapshot
            .workspaces
            .iter()
            .enumerate()
            .filter(|(_, workspace)| !pins.contains_key(workspace.workspace_id.as_str()))
    };
    let mut members = HashMap::<&str, Vec<usize>>::new();
    for (index, workspace) in unpinned() {
        if let Some(worktree) = &workspace.worktree {
            members.entry(&worktree.key).or_default().push(index);
        }
    }
    let grouped = members
        .iter()
        .filter(|(_, indices)| {
            indices.iter().any(|index| {
                snapshot.workspaces[*index]
                    .worktree
                    .as_ref()
                    .is_some_and(|worktree| worktree.is_linked_worktree)
            }) && indices.iter().any(|index| {
                snapshot.workspaces[*index]
                    .worktree
                    .as_ref()
                    .is_some_and(|worktree| !worktree.is_linked_worktree)
            })
        })
        .map(|(key, _)| *key)
        .collect::<HashSet<_>>();
    let mut emitted = HashSet::<&str>::new();
    for (index, workspace) in unpinned() {
        let Some(worktree) = workspace
            .worktree
            .as_ref()
            .filter(|worktree| grouped.contains(worktree.key.as_str()))
        else {
            entries.push(WorkspaceEntry {
                index,
                indented: false,
                last_child: false,
                pinned: false,
            });
            continue;
        };
        if !emitted.insert(&worktree.key) {
            continue;
        }
        let Some(group_members) = members.get(worktree.key.as_str()) else {
            continue;
        };
        for parent in group_members.iter().copied().filter(|member| {
            snapshot.workspaces[*member]
                .worktree
                .as_ref()
                .is_some_and(|worktree| !worktree.is_linked_worktree)
        }) {
            entries.push(WorkspaceEntry {
                index: parent,
                indented: false,
                last_child: false,
                pinned: false,
            });
        }
        if collapsed_groups.contains(&worktree.key) {
            if let Some(active) = group_members.iter().copied().find(|member| {
                let workspace = &snapshot.workspaces[*member];
                workspace.focused
                    && workspace
                        .worktree
                        .as_ref()
                        .is_some_and(|worktree| worktree.is_linked_worktree)
            }) {
                entries.push(WorkspaceEntry {
                    index: active,
                    indented: true,
                    last_child: true,
                    pinned: false,
                });
            }
            continue;
        }
        let mut children = group_members
            .iter()
            .copied()
            .filter(|member| {
                snapshot.workspaces[*member]
                    .worktree
                    .as_ref()
                    .is_some_and(|worktree| worktree.is_linked_worktree)
            })
            .peekable();
        while let Some(child) = children.next() {
            entries.push(WorkspaceEntry {
                index: child,
                indented: true,
                last_child: children.peek().is_none(),
                pinned: false,
            });
        }
    }
    entries
}

fn parent_group_key<'a>(
    snapshot: &'a ClientShellSnapshot,
    index: usize,
    pinned_ids: &[String],
) -> Option<&'a str> {
    let workspace = snapshot.workspaces.get(index)?;
    let worktree = workspace.worktree.as_ref()?;
    if worktree.is_linked_worktree {
        return None;
    }
    snapshot
        .workspaces
        .iter()
        .any(|candidate| {
            candidate.worktree.as_ref().is_some_and(|candidate| {
                candidate.key == worktree.key && candidate.is_linked_worktree
            }) && !pinned_ids.contains(&candidate.workspace_id)
        })
        .then_some(worktree.key.as_str())
}

pub(in crate::client::shell) fn workspace_close_is_group(
    snapshot: &ClientShellSnapshot,
    workspace: &ClientShellWorkspace,
) -> bool {
    let Some(worktree) = workspace
        .worktree
        .as_ref()
        .filter(|worktree| !worktree.is_linked_worktree)
    else {
        return false;
    };
    let mut has_child = false;
    for member in &snapshot.workspaces {
        if member.workspace_id == workspace.workspace_id {
            continue;
        }
        if let Some(candidate) = member
            .worktree
            .as_ref()
            .filter(|candidate| candidate.key == worktree.key)
        {
            if !candidate.is_linked_worktree {
                return false;
            }
            has_child = true;
        }
    }
    has_child
}

pub(in crate::client::shell) fn render_workspace_decoration(
    buffer: &mut Buffer,
    workspace_rect: Rect,
    snapshot: &ClientShellSnapshot,
    entry: &WorkspaceEntry,
    collapsed_groups: &HashSet<String>,
    pinned_ids: &[String],
    palette: &Palette,
) -> Option<(Rect, String)> {
    if workspace_rect.is_empty() {
        return None;
    }
    let toggle = Rect::new(
        workspace_rect.right().saturating_sub(1),
        workspace_rect.y,
        1,
        1,
    );
    if entry.pinned {
        put_text(
            buffer,
            toggle.x,
            toggle.y,
            toggle.width,
            "↑",
            Style::default().fg(palette.accent),
        );
        return None;
    }
    let key = parent_group_key(snapshot, entry.index, pinned_ids)?;
    put_text(
        buffer,
        toggle.x,
        toggle.y,
        toggle.width,
        if collapsed_groups.contains(key) {
            "▸"
        } else {
            "▾"
        },
        Style::default().fg(palette.accent),
    );
    Some((toggle, key.to_owned()))
}

pub(in crate::client::shell) fn displayed_workspace_status(
    snapshot: &ClientShellSnapshot,
    workspace: &ClientShellWorkspace,
    entry: &WorkspaceEntry,
    collapsed_groups: &HashSet<String>,
    pinned_ids: &[String],
) -> crate::api::schema::AgentStatus {
    if entry.pinned {
        return workspace.agent_status;
    }
    let Some(worktree) = workspace
        .worktree
        .as_ref()
        .filter(|worktree| !worktree.is_linked_worktree)
    else {
        return workspace.agent_status;
    };
    if !collapsed_groups.contains(&worktree.key) {
        return workspace.agent_status;
    }
    snapshot
        .workspaces
        .iter()
        .filter(|candidate| {
            candidate.worktree.as_ref().is_some_and(|member| {
                member.key == worktree.key
                    && (member.is_linked_worktree
                        || candidate.workspace_id == workspace.workspace_id)
            }) && !pinned_ids.contains(&candidate.workspace_id)
        })
        .map(|candidate| candidate.agent_status)
        .max_by_key(|status| status_priority(*status))
        .unwrap_or(workspace.agent_status)
}

pub(in crate::client::shell) fn workspace_rows(
    workspace: &ClientShellWorkspace,
    status: crate::api::schema::AgentStatus,
    indented: bool,
    config: &SpacesSidebarConfig,
) -> Vec<Vec<crate::ui::ResolvedToken>> {
    let label = if indented && !workspace.custom_label {
        workspace
            .branch
            .as_deref()
            .and_then(|branch| branch.strip_prefix("worktree/").or(Some(branch)))
            .unwrap_or(&workspace.label)
    } else {
        &workspace.label
    };
    let token_values = workspace.tokens.iter().cloned().collect::<HashMap<_, _>>();
    crate::ui::sidebar_space_rows(
        config,
        crate::ui::SpaceTokenContext {
            workspace: label,
            branch: workspace
                .branch
                .as_deref()
                .or_else(|| workspace.worktree.is_none().then_some("(no git)")),
            state_text: status_text(status),
            ahead_behind: workspace.git_ahead_behind,
            tokens: &token_values,
            suppress_git_details: indented,
        },
    )
}

pub(in crate::client::shell) fn render_workspace_rows(
    buffer: &mut Buffer,
    area: Rect,
    status: crate::api::schema::AgentStatus,
    indicators: crate::config::StatusIndicatorStyle,
    entry: &WorkspaceEntry,
    rows: Vec<Vec<crate::ui::ResolvedToken>>,
    focused: bool,
    selected: bool,
    navigating: bool,
    dragged: bool,
    palette: &Palette,
) {
    for (row_index, row) in rows.iter().enumerate() {
        let y = area.y + row_index as u16;
        if y >= area.bottom() {
            break;
        }
        let mut x = area.x;
        if entry.indented {
            let prefix = if row_index == 0 {
                if entry.last_child {
                    "   └─ "
                } else {
                    "   ├─ "
                }
            } else if entry.last_child {
                "        "
            } else {
                "   │    "
            };
            x = put_segment(
                buffer,
                x,
                y,
                area.right(),
                prefix,
                Style::default().fg(palette.overlay0),
            );
        } else if row_index == 0 {
            x = x.saturating_add(1);
        } else {
            x = x.saturating_add(3);
        }
        let highlighted = focused || dragged;
        let workspace_style = Style::default()
            .fg(if highlighted {
                palette.text
            } else {
                palette.subtext0
            })
            .add_modifier(if highlighted {
                Modifier::BOLD
            } else {
                Modifier::empty()
            });
        let secondary_style = Style::default().fg(if focused {
            palette.mauve
        } else {
            palette.overlay0
        });
        let spans = crate::ui::resolved_token_spans(
            row,
            (
                status_icon(status, indicators),
                Style::default().fg(status_color(status, palette)),
            ),
            Style::default().fg(status_color(status, palette)),
            workspace_style,
            secondary_style,
            Style::default().fg(palette.overlay1),
            palette,
            area.right().saturating_sub(2).saturating_sub(x) as usize,
        );
        Paragraph::new(Line::from(spans)).render(
            Rect::new(x, y, area.right().saturating_sub(2).saturating_sub(x), 1),
            buffer,
        );
    }

    let background = if selected {
        Some(workspace_selection_background(palette))
    } else if dragged {
        Some(palette.surface1)
    } else if focused {
        Some(workspace_active_background(palette, navigating))
    } else {
        None
    };
    if let Some(background) = background {
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                buffer[(x, y)].set_bg(background);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ClientShellWorktree;

    fn pin_projection_snapshot() -> ClientShellSnapshot {
        let mut snapshot = crate::client::shell::tests::snapshot();
        let base = snapshot.workspaces.pop().unwrap();
        for (id, linked) in [
            ("child-a", Some(true)),
            ("standalone", None),
            ("parent", Some(false)),
            ("child-b", Some(true)),
            ("child-c", Some(true)),
        ] {
            let mut workspace = base.clone();
            workspace.workspace_id = id.into();
            workspace.focused = id == "child-c";
            workspace.worktree = linked.map(|is_linked_worktree| ClientShellWorktree {
                key: "repo".into(),
                label: "repo".into(),
                is_linked_worktree,
            });
            snapshot.workspaces.push(workspace);
        }
        snapshot
    }

    fn pin_projection<'a>(
        snapshot: &'a ClientShellSnapshot,
        collapsed: &HashSet<String>,
        pinned: &[String],
    ) -> Vec<(&'a str, bool, bool, bool)> {
        workspace_entries_with_pins(snapshot, collapsed, pinned)
            .into_iter()
            .map(|entry| {
                (
                    snapshot.workspaces[entry.index].workspace_id.as_str(),
                    entry.pinned,
                    entry.indented,
                    entry.last_child,
                )
            })
            .collect()
    }

    #[test]
    fn space_pin_projection_keeps_unpinned_children_in_their_group() {
        let snapshot = pin_projection_snapshot();
        let pinned = [
            "child-b".into(),
            "missing".into(),
            "standalone".into(),
            "child-b".into(),
        ];
        assert_eq!(
            pin_projection(&snapshot, &HashSet::new(), &pinned),
            [
                ("child-b", true, false, false),
                ("standalone", true, false, false),
                ("parent", false, false, false),
                ("child-a", false, true, false),
                ("child-c", false, true, true),
            ]
        );
        assert_eq!(
            pin_projection(&snapshot, &HashSet::from(["repo".into()]), &pinned),
            [
                ("child-b", true, false, false),
                ("standalone", true, false, false),
                ("parent", false, false, false),
                ("child-c", false, true, true),
            ]
        );
    }

    #[test]
    fn space_pin_compact_projection_uses_pin_order_before_raw_order() {
        let snapshot = pin_projection_snapshot();
        let pinned = [
            "child-b".into(),
            "missing".into(),
            "parent".into(),
            "child-b".into(),
        ];
        let rows = compact_workspace_entries(&snapshot, &pinned)
            .map(|entry| {
                (
                    snapshot.workspaces[entry.index].workspace_id.as_str(),
                    entry.pinned,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                ("child-b", true),
                ("parent", true),
                ("child-a", false),
                ("standalone", false),
                ("child-c", false),
            ]
        );
    }

    #[test]
    fn space_pin_projection_keeps_orphaned_children_visible() {
        let snapshot = pin_projection_snapshot();
        assert_eq!(
            pin_projection(
                &snapshot,
                &HashSet::from(["repo".into()]),
                &["parent".into(), "child-b".into()],
            ),
            [
                ("parent", true, false, false),
                ("child-b", true, false, false),
                ("child-a", false, false, false),
                ("standalone", false, false, false),
                ("child-c", false, false, false),
            ]
        );
    }
}
