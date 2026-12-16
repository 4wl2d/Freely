use super::*;
use freely_storage::PanelGeometry;

#[test]
fn a_completed_move_can_cross_hide_but_cannot_follow_its_acknowledgement() {
    let (mut host, _directory) = fixture_host();
    let (pid, _commands) = visible_panel(&mut host);
    let moved = PanelGeometry {
        display_id: 1,
        display_uuid: None,
        expanded: true,
        x: 300.,
        y: 175.,
        width: 720.,
        height: 520.,
    };
    // The shortcut and the panel's mouse-up have independent producers.
    host.action(ShellAction::Hide);
    host.reconcile_panel();
    host.panel_event(pid, PanelEvent::MovedExpandedPanel(moved.clone()));
    host.panel_event(
        pid,
        PanelEvent::Hidden {
            revision: host.revision,
            snapshot: PanelSnapshot::default(),
            completed_compact_drag: None,
            completed_expanded_drag: None,
        },
    );
    assert!(!host.status().visible);
    host.panel_event(
        pid,
        PanelEvent::MovedExpandedPanel(PanelGeometry {
            x: 500.,
            ..moved.clone()
        }),
    );
    host.flush_panel_writes();
    let settings = host.desktop_settings.unwrap().read_existing().unwrap();
    assert_eq!(settings.preferences.panel.geometries, [moved]);
}

#[test]
fn the_same_panel_receives_a_deferred_lock_result_across_hide() {
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    host.pending_start = Some(PendingStart::default());
    host.panel_event(
        pid,
        PanelEvent::SetPositionLock {
            revision: host.revision,
            locked: true,
        },
    );
    host.flush_panel_writes();
    host.action(ShellAction::Hide);
    host.pending_start = None;
    host.flush_panel_writes();
    host.reconcile_panel();
    assert!(commands
        .try_iter()
        .any(|command| matches!(command, PanelCommand::PositionLockResult(Ok(true)))));
}

#[test]
fn a_lock_request_from_an_old_view_gets_an_explicit_rejection() {
    let (mut host, _directory) = fixture_host();
    let (pid, commands) = visible_panel(&mut host);
    let revision = host.revision;
    host.action(ShellAction::Hide);
    host.panel_event(
        pid,
        PanelEvent::SetPositionLock {
            revision,
            locked: true,
        },
    );
    host.flush_panel_writes();
    host.reconcile_panel();
    assert!(commands
        .try_iter()
        .any(|command| matches!(command, PanelCommand::PositionLockResult(Err(())))));
    let settings = host.desktop_settings.unwrap().read_existing().unwrap();
    assert!(!settings.preferences.panel.position_locked);
}

#[test]
fn a_replacement_panel_never_receives_the_old_lock_result() {
    let (mut host, _directory) = fixture_host();
    let (pid, _commands) = visible_panel(&mut host);
    host.panel_event(
        pid,
        PanelEvent::SetPositionLock {
            revision: host.revision,
            locked: true,
        },
    );
    host.action(ShellAction::Hide);
    host.panel = None;
    let (_, commands) = visible_panel(&mut host);
    host.flush_panel_writes();
    host.reconcile_panel();
    assert!(!commands
        .try_iter()
        .any(|command| matches!(command, PanelCommand::PositionLockResult(_))));
}
