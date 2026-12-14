//! Stable display UUIDs take precedence over transient numeric IDs.
//! Preserve defaults for both omitted and explicit nulls in legacy documents.

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

fn default_true() -> bool {
    true
}

fn default_true_on_null<'de, D: Deserializer<'de>>(decoder: D) -> Result<bool, D::Error> {
    Ok(Option::<bool>::deserialize(decoder)?.unwrap_or(true))
}

fn default_empty_geometries_on_null<'de, D: Deserializer<'de>>(
    decoder: D,
) -> Result<Vec<PanelGeometry>, D::Error> {
    Ok(Option::<Vec<PanelGeometry>>::deserialize(decoder)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelPreferences {
    #[serde(default = "default_true", deserialize_with = "default_true_on_null")]
    pub position_locked: bool,
    #[serde(default = "default_true", deserialize_with = "default_true_on_null")]
    pub translucent_background: bool,
    #[serde(default, deserialize_with = "default_empty_geometries_on_null")]
    pub geometries: Vec<PanelGeometry>,
    #[serde(
        default,
        rename = "lastDisplayID",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_display_id: Option<u32>,
    #[serde(
        default,
        rename = "lastDisplayUUID",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_display_uuid: Option<String>,
}

impl Default for PanelPreferences {
    fn default() -> Self {
        Self {
            position_locked: true,
            translucent_background: true,
            geometries: Vec::new(),
            last_display_id: None,
            last_display_uuid: None,
        }
    }
}

impl PanelPreferences {
    pub(super) fn is_valid(&self) -> bool {
        let mut ids = HashSet::new();
        self.last_display_uuid
            .as_deref()
            .is_none_or(valid_display_uuid)
            && self.geometries.len() <= 32
            && self
                .geometries
                .iter()
                .all(|geometry| geometry.is_valid() && ids.insert(geometry.id()))
    }

    pub fn geometry(
        &self,
        display_id: u32,
        display_uuid: Option<&str>,
        expanded: bool,
    ) -> Option<&PanelGeometry> {
        if let Some(uuid) = display_uuid {
            if let Some(saved) = self.geometries.iter().find(|g| {
                g.expanded == expanded
                    && g.display_uuid
                        .as_deref()
                        .is_some_and(|saved| saved.eq_ignore_ascii_case(uuid))
            }) {
                return Some(saved);
            }
        }
        self.geometries.iter().find(|g| {
            g.expanded == expanded && g.display_id == display_id && g.display_uuid.is_none()
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelGeometry {
    #[serde(rename = "displayID")]
    pub display_id: u32,
    pub expanded: bool,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(
        default,
        rename = "displayUUID",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_uuid: Option<String>,
}

impl PanelGeometry {
    pub fn id(&self) -> String {
        let key = self
            .display_uuid
            .as_deref()
            .map(str::to_lowercase)
            .unwrap_or_else(|| self.display_id.to_string());
        format!("{key}:{}", self.expanded)
    }

    pub fn is_valid(&self) -> bool {
        let uuid_ok = self.display_uuid.as_deref().is_none_or(valid_display_uuid);
        uuid_ok
            && [self.x, self.y, self.width, self.height]
                .iter()
                .all(|v| v.is_finite())
            && self.x.abs() <= 100_000.0
            && self.y.abs() <= 100_000.0
            && (1.0..=16_384.0).contains(&self.width)
            && (1.0..=16_384.0).contains(&self.height)
    }
}

fn valid_display_uuid(value: &str) -> bool {
    value.len() == uuid::fmt::Hyphenated::LENGTH && Uuid::parse_str(value).is_ok()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayPreferences {
    pub opacity: f64,
    pub text_size: f64,
    pub width: f64,
    pub height: f64,
    pub click_through: bool,
    pub initially_visible: bool,
    pub expanded: bool,
}

impl Default for OverlayPreferences {
    fn default() -> Self {
        Self {
            opacity: 0.94,
            text_size: 15.0,
            width: 420.0,
            height: 240.0,
            click_through: false,
            initially_visible: true,
            expanded: false,
        }
    }
}

impl OverlayPreferences {
    pub(super) fn is_valid(&self) -> bool {
        (0.35..=1.0).contains(&self.opacity)
            && (11.0..=32.0).contains(&self.text_size)
            && (280.0..=1_400.0).contains(&self.width)
            && (120.0..=1_200.0).contains(&self.height)
    }
}
