#pragma once

// Only the explicitly requested hosted ARM64 run may change Text size.
// Keep the mutation and its rollback together, independent of panel lifetime.
#include "Controls.h"
#include "Evidence.h"

#include <roapi.h>
#include <windows.ui.viewmanagement.h>

#ifdef _MSC_VER
#pragma comment(lib, "runtimeobject.lib")
#endif

#include <algorithm>
#include <chrono>
#include <iterator>
#include <optional>
#include <variant>

namespace freely::text_size {

struct WinRtApartment {
    WinRtApartment() = default;
    WinRtApartment(const WinRtApartment&) = delete;
    WinRtApartment& operator=(const WinRtApartment&) = delete;
    const HRESULT result = RoInitialize(RO_INIT_MULTITHREADED);
    ~WinRtApartment() {
        if (SUCCEEDED(result)) {
            RoUninitialize();
        }
    }
};

struct PerMonitorDpi {
    PerMonitorDpi() = default;
    PerMonitorDpi(const PerMonitorDpi&) = delete;
    PerMonitorDpi& operator=(const PerMonitorDpi&) = delete;
    const DPI_AWARENESS_CONTEXT previous =
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    ~PerMonitorDpi() {
        if (previous) {
            SetThreadDpiAwarenessContext(previous);
        }
    }
};

using UiSettings2 = ABI::Windows::UI::ViewManagement::IUISettings2;

inline ComPtr<UiSettings2> open_text_scale() {
    constexpr wchar_t class_name[] = L"Windows.UI.ViewManagement.UISettings";
    HSTRING name = nullptr;
    ComPtr<UiSettings2> settings;
    if (SUCCEEDED(WindowsCreateString(class_name, static_cast<UINT32>(std::size(class_name) - 1), &name))) {
        ComPtr<IInspectable> instance;
        const auto result = RoActivateInstance(name, instance.GetAddressOf());
        WindowsDeleteString(name);
        if (SUCCEEDED(result) && instance) {
            instance->QueryInterface(IID_PPV_ARGS(settings.GetAddressOf()));
        }
    }
    return settings;
}

inline std::optional<double> read_text_scale(UiSettings2& settings) {
    double factor = 0;
    return SUCCEEDED(settings.get_TextScaleFactor(&factor)) && factor >= 1.0 && factor <= 2.25
        ? std::optional<double>(factor) : std::nullopt;
}

inline bool settled_text_size(const LiveSettingsScope& scope, UiSettings2& winrt, double percent) {
    const auto controls = scope.controls();
    return controls && controls->value == percent && !controls->apply_enabled
        && read_text_scale(winrt) == percent / 100;
}

inline bool select_text_size(const LiveSettingsScope& scope, double percent,
        std::optional<double> expected_original = std::nullopt, bool* attempted = nullptr) {
    const auto controls = scope.controls();
    if (!controls || percent < controls->minimum || percent > controls->maximum
        || (expected_original && (controls->value != *expected_original || controls->apply_enabled))) {
        return false;
    }
    if (controls->value == percent) {
        return true;
    }
    if (!scope.verified()) {
        return false;
    }
    if (attempted) {
        *attempted = true;
    }
    return SUCCEEDED(controls->range->SetValue(percent));
}

inline bool apply_text_size(const LiveSettingsScope& scope, UiSettings2& winrt, double percent,
        Clock::time_point deadline) {
    while (Clock::now() < deadline) {
        const auto controls = scope.controls();
        if (!controls) {
            return false;
        }
        if (controls->value == percent) {
            if (controls->apply_enabled) {
                return scope.verified() && SUCCEEDED(controls->apply->Invoke());
            }
            if (read_text_scale(winrt) == percent / 100) {
                return true;
            }
        }
        Sleep(100);
    }
    return false;
}

inline std::optional<ScaleSample> wait_for_compact_scale(const CompactPanelPin& panel,
        const LiveSettingsScope& scope, UiSettings2& winrt, double percent, Clock::time_point deadline,
        const PanelGeometry* baseline = nullptr) {
    const auto factor = percent / 100;
    std::optional<PanelGeometry> previous;
    while (Clock::now() < deadline) {
        const auto geometry = panel.measure();
        if (!geometry || (baseline && !same_panel_extent(*baseline, *geometry))) {
            return std::nullopt;
        }
        if (read_text_scale(winrt) == factor && expected_compact_size(*geometry, factor)) {
            if (previous && same_panel_extent(*previous, *geometry) && previous->height == geometry->height
                && settled_text_size(scope, winrt, percent)) {
                const auto after = panel.measure();
                if (after && same_panel_extent(*geometry, *after) && after->height == geometry->height
                    && read_text_scale(winrt) == factor) {
                    return ScaleSample{percent, factor, *after};
                }
                return std::nullopt;
            }
            previous = geometry;
        } else {
            previous.reset();
        }
        Sleep(100);
    }
    return std::nullopt;
}

inline std::optional<LiveSettingsWindow> wait_for_settled_scale(const LiveSettingsRoute& route,
        UiSettings2& winrt, double percent, Clock::time_point deadline) {
    while (Clock::now() < deadline) {
        if (read_text_scale(winrt) == percent / 100) {
            auto pin = route.pin(std::min(deadline, Clock::now() + std::chrono::seconds(2)));
            if (pin.window) {
                const LiveSettingsScope scope{route, *pin.window, false};
                if (settled_text_size(scope, winrt, percent)) {
                    Sleep(100);
                    if (Clock::now() < deadline && settled_text_size(scope, winrt, percent)) {
                        return std::move(pin.window);
                    }
                }
            }
        }
        Sleep(100);
    }
    return std::nullopt;
}

inline std::optional<LiveSettingsWindow> restore_text_size(const LiveSettingsRoute& route,
        UiSettings2& winrt, double original, Clock::time_point deadline) {
    for (unsigned attempt = 0; attempt < 2 && Clock::now() < deadline; ++attempt) {
        const auto pin = route.pin(std::min(deadline, Clock::now() + std::chrono::seconds(3)));
        if (pin.window) {
            // Larger text can push a control below the viewport. Only rollback
            // may write through an offscreen control with fully verified ancestry.
            const LiveSettingsScope scope{route, *pin.window, false};
            if (select_text_size(scope, original)
                && apply_text_size(scope, winrt, original,
                    std::min(deadline, Clock::now() + std::chrono::seconds(3)))) {
                break;
            }
        }
    }
    return wait_for_settled_scale(route, winrt, original, deadline);
}

inline int observe_installed_text_scale(const LiveScaleRequest& request, const CompactPanelPin& panel,
        LiveSettingsRoute route) {
    LiveScaleEvidence evidence;
    WinRtApartment apartment;
    PerMonitorDpi dpi_context;
    if (FAILED(apartment.result) || !dpi_context.previous) {
        evidence.reason = "liveScaleApartmentUnavailable";
        return finish_live_scale(request, evidence);
    }
    auto winrt = open_text_scale();
    if (!winrt) {
        evidence.reason = "winRtTextScaleUnavailable";
        return finish_live_scale(request, evidence);
    }
    auto pinned = route.pin(Clock::now() + std::chrono::seconds(3));
    if (!pinned.window && route.original) {
        // This is the only opportunity to adopt a successor, before preparing
        // any write. The chosen HWND and thread stay pinned through recovery.
        route.successor = pin_settings_successor(route.owner, route.preexisting, *route.original);
        if (route.successor) {
            pinned = {LiveSettingsWindow(*route.successor)};
        }
    }
    if (!pinned.window) {
        evidence.reason = pinned.reason;
        if (route.original) {
            evidence.direct_window_observation = observe_unavailable_original_window(route.owner, *route.original);
        }
        return finish_live_scale(request, evidence);
    }
    const LiveSettingsScope scope{route, *pinned.window};
    evidence.hosted_frame_verified = std::holds_alternative<HostedSettingsFrame>(*pinned.window);
    evidence.direct_original_verified = std::holds_alternative<OriginalSettingsWindow>(*pinned.window);
    evidence.direct_successor_verified = std::holds_alternative<SuccessorSettingsWindow>(*pinned.window);
    evidence.baseline = wait_for_compact_scale(panel, scope, *winrt.Get(), 100,
        Clock::now() + std::chrono::seconds(5));
    if (!evidence.baseline) {
        evidence.reason = "baselineScaleOrCompactGeometryUnverified";
        return finish_live_scale(request, evidence);
    }
    const auto original = evidence.baseline->slider;
    const auto& baseline = evidence.baseline->panel;
    evidence.status = "failed";
    evidence.reason = "restorePending";
    evidence.mutation_pending = true;
    if (!write_live_scale_evidence(request.receipt, evidence)) {
        return 1;
    }

    const char* scale_failure = nullptr;
    try {
        if (!panel.verified() || !settled_text_size(scope, *winrt.Get(), original)
            || !select_text_size(scope, 200, original, &evidence.write_attempted)) {
            scale_failure = "sliderSetUnconfirmed";
        } else if (!panel.verified()
            || !apply_text_size(scope, *winrt.Get(), 200, Clock::now() + std::chrono::seconds(6))) {
            scale_failure = "scaleApplyUnconfirmed";
        } else {
            const auto scaled_pin = wait_for_settled_scale(route, *winrt.Get(), 200,
                Clock::now() + std::chrono::seconds(8));
            if (!scaled_pin) {
                scale_failure = "appliedTextSizeUnverified";
            } else {
                const LiveSettingsScope scaled_scope{route, *scaled_pin, false};
                evidence.scaled = wait_for_compact_scale(panel, scaled_scope, *winrt.Get(), 200,
                    Clock::now() + std::chrono::seconds(8), &baseline);
                if (!evidence.scaled) {
                    scale_failure = "scaledCompactGeometryUnverified";
                }
            }
        }
    } catch (...) {
        scale_failure = "liveScaleObservationFailed";
    }

    if (!evidence.write_attempted) {
        evidence.status = "noOp";
        evidence.reason = scale_failure ? scale_failure : "liveScaleWriteNotAttempted";
        evidence.mutation_pending = false;
        return finish_live_scale(request, evidence);
    }

    // Restore even when applying the change or observing Freely failed. Re-pin
    // only within the still-held Settings process, independently of the panel.
    evidence.restore_attempted = true;
    try {
        const auto restore_pin = restore_text_size(route, *winrt.Get(), original,
            Clock::now() + std::chrono::seconds(18));
        if (restore_pin) {
            const LiveSettingsScope restore_scope{route, *restore_pin, false};
            evidence.restore_verified = true;
            evidence.restored = wait_for_compact_scale(panel, restore_scope, *winrt.Get(), original,
                Clock::now() + std::chrono::seconds(6), &baseline);
        }
    } catch (...) {
        // Until the original slider and WinRT values have both been observed,
        // neither successful Apply nor VM disposal counts as restoration.
    }
    evidence.mutation_pending = !evidence.restore_verified;
    if (!evidence.restore_verified) {
        evidence.reason = "originalTextSizeRestoreUnverified";
    } else if (scale_failure) {
        evidence.reason = scale_failure;
    } else if (!evidence.restored || evidence.restored->panel.height != baseline.height) {
        evidence.reason = "restoredCompactGeometryUnverified";
    } else {
        evidence.status = "observed";
        evidence.reason = "none";
    }
    return finish_live_scale(request, evidence);
}

} // namespace freely::text_size
