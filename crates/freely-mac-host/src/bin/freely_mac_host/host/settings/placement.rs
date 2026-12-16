use freely_storage::{DesktopSettingsStore, PanelGeometry, PanelPreferences, PreferencesError};

pub(in crate::host) fn last_panel_placement(
    preferences: &PanelPreferences,
    expanded: bool,
) -> Option<&PanelGeometry> {
    preferences
        .last_display_id
        .and_then(|id| preferences.geometry(id, preferences.last_display_uuid.as_deref(), expanded))
        .or_else(|| {
            preferences
                .geometries
                .iter()
                .rev()
                .find(|geometry| geometry.expanded == expanded)
        })
}

// Placement shares the settings document with capture and provider choices.
// Keep its revision stable until the child has admitted the committed Start.
#[derive(Default)]
pub(in crate::host) struct PanelWrites {
    moves: Vec<PanelGeometry>,
    pub(in crate::host) lock: Option<(u64, bool)>,
}

impl PanelWrites {
    pub(in crate::host) fn moved(&mut self, geometry: PanelGeometry) {
        if !geometry.is_valid() || self.lock.is_some_and(|(_, locked)| locked) {
            return;
        }
        let id = geometry.id();
        self.moves.retain(|saved| saved.id() != id);
        if self.moves.len() < 32 {
            self.moves.push(geometry);
        }
    }

    pub(in crate::host) fn flush(
        &mut self,
        store: Option<&DesktopSettingsStore>,
        starting: bool,
    ) -> Option<(u64, Result<bool, ()>)> {
        if starting {
            return None;
        }
        for geometry in self.moves.drain(..) {
            save_panel_placement(store, geometry);
        }
        let (launch_revision, locked) = self.lock.take()?;
        let result = store
            .ok_or(())
            .and_then(|store| store.save_panel_position_lock(locked).map_err(|_| ()))
            .map(|()| locked);
        Some((launch_revision, result))
    }
}

pub(super) fn save_panel_placement(store: Option<&DesktopSettingsStore>, geometry: PanelGeometry) {
    let Some(store) = store.filter(|_| geometry.is_valid()) else {
        return;
    };
    let persist = || -> Result<(), PreferencesError> {
        let mut writer = store.open_writer()?;
        let mut settings = store.read_existing()?;
        let panel = &mut settings.preferences.panel;
        // A queued drag or final Hide receipt can outlive the move it describes.
        if panel.position_locked {
            return Ok(());
        }
        let key = geometry.id();
        let existing = panel.geometries.iter().position(|saved| saved.id() == key);
        if panel.last_display_id == Some(geometry.display_id)
            && panel.last_display_uuid == geometry.display_uuid
            && existing.is_some_and(|index| panel.geometries[index] == geometry)
        {
            return Ok(());
        }
        match existing {
            Some(index) => panel.geometries[index] = geometry.clone(),
            None if panel.geometries.len() < 32 => panel.geometries.push(geometry.clone()),
            None => return Err(PreferencesError::InvalidConfiguration),
        }
        panel.last_display_id = Some(geometry.display_id);
        panel.last_display_uuid = geometry.display_uuid;
        writer.save(&settings)
    };
    if persist().is_err() {
        eprintln!("Could not save Freely's panel position");
    }
}
