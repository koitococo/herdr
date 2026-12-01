use super::*;

pub(super) fn ordered_agents(
    snapshot: &ClientShellSnapshot,
    sort: crate::config::AgentPanelSortConfig,
) -> Vec<&crate::protocol::ClientShellAgent> {
    if snapshot.agent_view_label.is_some() {
        return snapshot
            .agent_order
            .iter()
            .filter_map(|pane_id| {
                snapshot
                    .agents
                    .iter()
                    .find(|agent| &agent.pane_id == pane_id)
            })
            .collect();
    }
    let mut agents = snapshot.agents.iter().collect::<Vec<_>>();
    if sort == crate::config::AgentPanelSortConfig::Priority {
        agents.sort_by_key(|agent| {
            (
                std::cmp::Reverse(status_priority(agent.agent_status)),
                std::cmp::Reverse(agent.state_change_seq),
            )
        });
    }
    agents
}

pub(super) fn next_attention_agent<'a>(
    agents: impl IntoIterator<Item = (&'a ClientEndpointId, &'a crate::protocol::ClientShellAgent)>,
    active_endpoint_id: &ClientEndpointId,
    focused_pane_id: Option<&str>,
) -> Option<(&'a ClientEndpointId, &'a str)> {
    use crate::api::schema::AgentStatus;

    let mut first = None;
    let mut passed_focus = false;
    for (endpoint_id, agent) in agents {
        if endpoint_id == active_endpoint_id && Some(agent.pane_id.as_str()) == focused_pane_id {
            passed_focus = true;
            continue;
        }
        if matches!(agent.agent_status, AgentStatus::Idle | AgentStatus::Working) {
            continue;
        }
        let target = (endpoint_id, agent.pane_id.as_str());
        if passed_focus {
            return Some(target);
        }
        first.get_or_insert(target);
    }
    first
}
