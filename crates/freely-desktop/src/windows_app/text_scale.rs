use gpui::{px, App, Global, Window};
use std::future::ready;
use tokio::sync::mpsc;
use windows::core::{IInspectable, Result};
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_SINGLETHREADED};
use windows::UI::ViewManagement::UISettings;

// GPUI's unscaled Windows rem is 16 logical pixels.
const BASE_REM: f32 = 16.0;

struct Apartment;

impl Apartment {
    fn initialize() -> Result<Self> {
        // GPUI has already initialized OLE on this STA.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // The app retains this guard and releases it on the same UI thread.
        unsafe { RoUninitialize() };
    }
}

struct TextScale {
    settings: UISettings,
    token: Option<i64>,
    factor: f32,
    _apartment: Apartment,
}

impl Global for TextScale {}

impl TextScale {
    fn new(changes: mpsc::Sender<()>) -> Result<Self> {
        let apartment = Apartment::initialize()?;
        let settings = UISettings::new()?;
        let handler = TypedEventHandler::<UISettings, IInspectable>::new(move |_, _| {
            // Coalesce callbacks and read the most recent value on the GPUI thread.
            let _ = changes.try_send(());
            Ok(())
        });
        let token = settings
            .TextScaleFactorChanged(&handler)
            .inspect_err(|_| tracing::warn!("Could not watch Windows text size settings"))
            .ok();
        let factor = read_factor(&settings).unwrap_or(1.0);
        Ok(Self {
            settings,
            token,
            factor,
            _apartment: apartment,
        })
    }
}

impl Drop for TextScale {
    fn drop(&mut self) {
        if let Some(token) = self.token {
            let _ = self.settings.RemoveTextScaleFactorChanged(token);
        }
    }
}

fn read_factor(settings: &UISettings) -> Option<f32> {
    let factor = settings.TextScaleFactor().ok()?;
    (1.0..=2.25).contains(&factor).then_some(factor as f32)
}

pub(super) fn observe(cx: &mut App) {
    let (changed, mut changes) = mpsc::channel(1);
    let Ok(scale) = TextScale::new(changed) else {
        tracing::warn!("Could not read Windows text size settings");
        return;
    };
    cx.set_global(scale);
    cx.on_app_quit(|cx| {
        drop(cx.remove_global::<TextScale>());
        ready(())
    })
    .detach();
    cx.spawn(async move |cx| {
        while changes.recv().await.is_some() {
            if cx
                .update(|cx| {
                    let Some(scale) = cx.try_global::<TextScale>() else {
                        return;
                    };
                    let updated = read_factor(&scale.settings);
                    if let Some(factor) = updated.filter(|f| *f != scale.factor) {
                        cx.global_mut::<TextScale>().factor = factor;
                        cx.refresh_windows();
                    }
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

pub(super) fn factor(cx: &App) -> f32 {
    cx.try_global::<TextScale>()
        .map_or(1.0, |scale| scale.factor)
}

pub(super) fn apply(window: &mut Window, cx: &App) {
    window.set_rem_size(px(BASE_REM * factor(cx)));
}
