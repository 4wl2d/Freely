#pragma once

// The discovery command prints JSON. The live command writes a separate
// receipt so its supervisor can detect interrupted restoration.
#include "CompactPanel.h"
#include "Controls.h"
#include "SettingsRoute.h"

#include <cmath>
#include <cstdio>
#include <optional>
#include <string>
#include <string_view>

namespace freely::text_size {

inline std::string cached_json(IUIAutomationElement* node, PROPERTYID property, bool include_text) {
    VARIANT value{};
    std::string json("null");
    if (SUCCEEDED(node->GetCachedPropertyValueEx(property, TRUE, &value))) {
        if (value.vt == VT_BOOL) {
            json = value.boolVal == VARIANT_TRUE ? "true" : "false";
        } else if (value.vt == VT_R8 && std::isfinite(value.dblVal)) {
            json = std::to_string(value.dblVal);
        } else if (value.vt == VT_BSTR && include_text) {
            const auto length = SysStringLen(value.bstrVal);
            if (length <= 200) {
                json = '"';
                for (UINT i = 0; i < length; ++i) {
                    const auto ch = static_cast<unsigned>(value.bstrVal[i]);
                    char escaped[7]{};
                    std::snprintf(escaped, sizeof(escaped), "\\u%04x", ch);
                    json += escaped;
                }
                json += '"';
            }
        }
    }
    VariantClear(&value);
    return json;
}

// Serialize cached UIA properties only for discovery reports. The live check
// repeatedly reacquires these controls and needs only their current values.
inline std::string describe_controls(const TextSizeControls& controls) {
    const auto describe = [&](IUIAutomationElement* node, bool is_slider) {
        std::string json;
        json += is_slider ? "{\"kind\":\"slider\",\"name\":\"Text size\""
                          : "{\"kind\":\"button\",\"name\":\"Apply\"";
        const auto property_json = [&](PROPERTYID property) {
            return cached_json(node, property, controls.include_automation_id);
        };
        if (controls.include_automation_id) {
            json += ",\"automationId\":" + property_json(UIA_AutomationIdPropertyId);
        }
        json += ",\"enabled\":" + property_json(UIA_IsEnabledPropertyId);
        if (is_slider) {
            json += ",\"rangeValue\":" + property_json(UIA_IsRangeValuePatternAvailablePropertyId);
            json += ",\"value\":" + property_json(UIA_RangeValueValuePropertyId);
            json += ",\"minimum\":" + property_json(UIA_RangeValueMinimumPropertyId);
            json += ",\"maximum\":" + property_json(UIA_RangeValueMaximumPropertyId);
            json += ",\"smallChange\":" + property_json(UIA_RangeValueSmallChangePropertyId);
            json += ",\"readOnly\":" + property_json(UIA_RangeValueIsReadOnlyPropertyId);
        } else {
            json += ",\"invoke\":" + property_json(UIA_IsInvokePatternAvailablePropertyId);
        }
        json += '}';
        return json;
    };
    const auto slider = describe(controls.slider.Get(), true);
    const auto apply = describe(controls.apply.Get(), false);
    return '[' + slider + ',' + apply + ']';
}

inline const char* json_bool(std::optional<bool> value) {
    return value.has_value() ? (*value ? "true" : "false") : "null";
}

inline int report(const LaunchChecks& checks, const char* status, const char* reason,
        const char* cleanup = "notAttempted", const std::string& controls = "[]") {
    std::printf("{\"schemaVersion\":1,\"status\":\"%s\",\"reason\":\"%s\","
        "\"uri\":\"ms-settings:easeofaccess-display\",\"settingWritten\":false,"
        "\"launcher\":{\"shellSucceeded\":%s,\"handleReturned\":%s,\"processAlive\":%s,"
        "\"sameSession\":%s,\"createdAfterLaunch\":%s,\"settingsImage\":%s,"
        "\"packagedActivationSucceeded\":%s,\"applicationIdentityMatches\":%s,\"uriNavigationSucceeded\":%s,"
        "\"navigationWindowRepinned\":%s,\"hostedFrameVerified\":%s},"
        "\"cleanup\":\"%s\",\"controls\":%s}\n",
        status, reason, json_bool(checks.shell_succeeded), json_bool(checks.handle_returned),
        json_bool(checks.process_alive), json_bool(checks.same_session),
        json_bool(checks.created_after_launch), json_bool(checks.settings_image),
        json_bool(checks.packaged_activation_succeeded), json_bool(checks.application_identity_matches),
        json_bool(checks.uri_navigation_succeeded), json_bool(checks.navigation_window_repinned),
        json_bool(checks.hosted_frame_verified), cleanup, controls.c_str());
    return std::string_view(status) == "failed" ? 1 : 0;
}

inline std::string scale_sample_json(const std::optional<ScaleSample>& sample) {
    if (!sample) {
        return "null";
    }
    return "{\"sliderValue\":" + std::to_string(sample->slider)
        + ",\"winrtFactor\":" + std::to_string(sample->factor)
        + ",\"dpi\":" + std::to_string(sample->panel.dpi)
        + ",\"clientWidth\":" + std::to_string(sample->panel.width)
        + ",\"clientHeight\":" + std::to_string(sample->panel.height) + '}';
}

inline const char* original_window_state_name(OriginalWindowState state) {
    switch (state) {
    case OriginalWindowState::process_unverified: return "processUnverified";
    case OriginalWindowState::enumeration_unavailable: return "enumerationUnavailable";
    case OriginalWindowState::missing: return "missing";
    case OriginalWindowState::owner_changed: return "ownerChanged";
    case OriginalWindowState::thread_changed: return "threadChanged";
    case OriginalWindowState::not_top_level: return "notTopLevel";
    case OriginalWindowState::hidden: return "hidden";
    case OriginalWindowState::minimized: return "minimized";
    case OriginalWindowState::visible: return "visible";
    }
    return "unknown";
}

inline std::string direct_window_observation_json(const std::optional<DirectWindowObservation>& observed) {
    if (!observed) {
        return "null";
    }
    const auto sample_json = [](const OriginalWindowObservation& sample) {
        return std::string("{\"originalState\":\"") + original_window_state_name(sample.state)
            + "\",\"visibleCountCappedAtTwo\":"
            + (sample.visible_count ? std::to_string(*sample.visible_count) : "null")
            + ",\"originalOnly\":" + json_bool(sample.original_only) + '}';
    };
    return "{\"first\":" + sample_json(observed->first) + ",\"second\":" + sample_json(observed->second)
        + ",\"stableAlternate\":" + json_bool(observed->stable_alternate)
        + ",\"stableAlternateIsOriginalRoot\":" + json_bool(observed->stable_alternate_is_original_root) + '}';
}

struct LiveScaleEvidence {
    const char* status = "noOp";
    const char* reason = "liveScalePreflightIncomplete";
    bool hosted_frame_verified = false;
    bool direct_original_verified = false;
    bool direct_successor_verified = false;
    bool write_attempted = false;
    bool mutation_pending = false;
    bool restore_attempted = false;
    bool restore_verified = false;
    std::optional<DirectWindowObservation> direct_window_observation;
    std::optional<ScaleSample> baseline;
    std::optional<ScaleSample> scaled;
    std::optional<ScaleSample> restored;
};

inline bool write_live_scale_evidence(const std::wstring& path, const LiveScaleEvidence& evidence) {
    const std::string json = std::string("{\"schemaVersion\":1,\"status\":\"") + evidence.status
        + "\",\"reason\":\"" + evidence.reason + "\""
        + ",\"hostedFrameVerified\":" + json_bool(evidence.hosted_frame_verified)
        + ",\"directOriginalVerified\":" + json_bool(evidence.direct_original_verified)
        + ",\"directSuccessorVerified\":" + json_bool(evidence.direct_successor_verified)
        + ",\"writeAttempted\":" + json_bool(evidence.write_attempted)
        + ",\"mutationPending\":" + json_bool(evidence.mutation_pending)
        + ",\"restoreAttempted\":" + json_bool(evidence.restore_attempted)
        + ",\"restoreVerified\":" + json_bool(evidence.restore_verified)
        + ",\"directWindowObservation\":" + direct_window_observation_json(evidence.direct_window_observation)
        + ",\"baseline\":" + scale_sample_json(evidence.baseline)
        + ",\"scaled\":" + scale_sample_json(evidence.scaled)
        + ",\"restored\":" + scale_sample_json(evidence.restored) + "}\n";
    const std::wstring temporary = path + L".tmp";
    const auto opened = CreateFileW(temporary.c_str(), GENERIC_WRITE, 0, nullptr,
        CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (opened == INVALID_HANDLE_VALUE) {
        return false;
    }
    const auto size = static_cast<DWORD>(json.size());
    DWORD written = 0;
    const bool flushed = WriteFile(opened, json.data(), size, &written, nullptr)
        && written == size && FlushFileBuffers(opened);
    const bool closed = CloseHandle(opened) != FALSE;
    if (!flushed || !closed
        || !MoveFileExW(temporary.c_str(), path.c_str(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)) {
        DeleteFileW(temporary.c_str());
        return false;
    }
    return true;
}

inline int finish_live_scale(const LiveScaleRequest& request, const LiveScaleEvidence& evidence) {
    return write_live_scale_evidence(request.receipt, evidence)
        && std::string_view(evidence.status) == "observed" ? 0 : 1;
}

} // namespace freely::text_size
