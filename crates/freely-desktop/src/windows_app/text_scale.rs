use super::{compact_position, SetupWindow, COMPACT_SIZE, MIN_WIDTH};
use gpui::{px, App, Global, Pixels, Window, WindowHandle};
use std::future::ready;
use tokio::sync::mpsc;
use windows::core::{IInspectable, Result};
use windows::Foundation::TypedEventHandler;
use windows::Win32::Foundation::HWND;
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

pub(super) fn initialize(cx: &mut App) -> Option<mpsc::Receiver<()>> {
    let (changed, changes) = mpsc::channel(1);
    let Ok(scale) = TextScale::new(changed) else {
        tracing::warn!("Could not read Windows text size settings");
        return None;
    };
    cx.set_global(scale);
    cx.on_app_quit(|cx| {
        drop(cx.remove_global::<TextScale>());
        ready(())
    })
    .detach();
    Some(changes)
}

pub(super) fn observe(
    primary: WindowHandle<SetupWindow>,
    mut changes: mpsc::Receiver<()>,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        while changes.recv().await.is_some() {
            let Ok(updated) = cx.update(|cx| {
                let scale = cx.try_global::<TextScale>()?;
                let previous = scale.factor;
                let factor = read_factor(&scale.settings).filter(|factor| *factor != previous)?;
                cx.global_mut::<TextScale>().factor = factor;
                cx.refresh_windows();
                Some((previous, factor))
            }) else {
                break;
            };
            let Some((previous, factor)) = updated else {
                continue;
            };
            let Ok(resize) = primary.update(cx, |view, window, _| {
                if view.display_ui_hidden() && view.primary_window(window) {
                    if let Some(live) = view
                        .desktop
                        .as_mut()
                        .filter(|desktop| !desktop.stopping)
                        .and_then(|desktop| desktop.meeting.as_mut())
                        .filter(|live| live.is_compact())
                    {
                        let baseline = live.compact_text_scale_before_show.unwrap_or(previous);
                        live.compact_text_scale_before_show =
                            (factor != baseline).then_some(baseline);
                    }
                    return None;
                }
                compact_resize(view, window, [previous, factor])
            }) else {
                break;
            };
            resize_client(resize);
        }
    })
    .detach();
}

pub(super) fn resize_after_show(
    primary: WindowHandle<SetupWindow>,
    revealed: HWND,
    cx: &mut gpui::AsyncApp,
) {
    let Ok(resize) = primary.update(cx, |view, window, cx| {
        if view.display_ui_hidden() || !view.primary_window(window) {
            return None;
        }
        let current_factor = factor(cx);
        let baseline = view
            .desktop
            .as_mut()?
            .meeting
            .as_mut()?
            .compact_text_scale_before_show
            .take()?;
        if current_factor == baseline {
            return None;
        }
        compact_resize(view, window, [baseline, current_factor])
            .filter(|(hwnd, _)| *hwnd == revealed)
    }) else {
        return;
    };
    resize_client(resize);
}

/// The strip holds the same words at every text size, so it gets wider with
/// them. A width that the person chose changes in the same measure.
fn strip_width(width: Pixels, [before, now]: [f32; 2]) -> Pixels {
    (width * (now / before)).max(MIN_WIDTH)
}

/// The size of the strip in device pixels after the text size changed.
fn compact_resize(
    view: &SetupWindow,
    window: &Window,
    factors: [f32; 2],
) -> Option<(HWND, [i32; 2])> {
    if !view.primary_window(window)
        || view.settings_window.is_some()
        || window.is_fullscreen()
        || view
            .display_share
            .as_ref()
            .is_some_and(|owner| owner.confirming)
        || view
            .desktop
            .as_ref()
            .is_some_and(|desktop| desktop.stopping)
    {
        return None;
    }
    let hwnd = compact_position::compact_window(view, window)?;
    let width = strip_width(window.viewport_size().width, factors);
    let height = COMPACT_SIZE.height * factors[1];
    let size = [width, height].map(|edge| (f32::from(edge) * window.scale_factor()).round() as i32);
    Some((hwnd, size))
}

fn resize_client(request: Option<(HWND, [i32; 2])>) {
    if let Some((hwnd, size)) = request {
        // SetWindowPos can synchronously dispatch messages back into GPUI.
        let _ = compact_position::resize_client(hwnd, size);
    }
}

pub(super) fn factor(cx: &App) -> f32 {
    cx.try_global::<TextScale>()
        .map_or(1.0, |scale| scale.factor)
}

pub(super) fn apply(window: &mut Window, cx: &App) {
    window.set_rem_size(px(BASE_REM * factor(cx)));
}

#[test]
fn the_strip_gets_wider_with_its_text_and_narrower_again() {
    use super::meeting_layout::compact_size;
    let usual = COMPACT_SIZE.width;
    for factor in [1.25, 1.5, 2., 2.25] {
        let wide = strip_width(usual, [1., factor]);
        // As wide as a strip that opens at this text size.
        assert_eq!(wide, compact_size(factor).width);
        assert_eq!(strip_width(wide, [factor, 1.]), usual);
    }
    assert_eq!(strip_width(px(700.), [1., 2.]), px(1400.));
    assert_eq!(strip_width(px(700.), [2., 1.]), MIN_WIDTH);
}
