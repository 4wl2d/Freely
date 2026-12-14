#pragma once

// Locate the slider and Apply button through UI Automation. The live check
// additionally requires proof that both controls belong to the selected route.
#include "SettingsRoute.h"

#include <oleauto.h>
#include <uiautomation.h>

#include <chrono>
#include <cmath>
#include <initializer_list>
#include <optional>
#include <string_view>
#include <utility>

namespace freely::text_size {

inline ComPtr<IUIAutomationCondition> exact_control(
        IUIAutomation2* automation, CONTROLTYPEID control, const wchar_t* expected_name) {
    ComPtr<IUIAutomationCondition> kind, name, combined;
    VARIANT type{};
    type.vt = VT_I4;
    type.lVal = control;
    if (FAILED(automation->CreatePropertyCondition(UIA_ControlTypePropertyId, type,
            kind.GetAddressOf())) || !kind) {
        return {};
    }
    VARIANT label{};
    label.vt = VT_BSTR;
    label.bstrVal = SysAllocString(expected_name);
    if (!label.bstrVal) {
        return {};
    }
    const auto name_result = automation->CreatePropertyCondition(UIA_NamePropertyId, label,
        name.GetAddressOf());
    VariantClear(&label);
    if (FAILED(name_result) || !name
        || FAILED(automation->CreateAndCondition(kind.Get(), name.Get(), combined.GetAddressOf()))) {
        return {};
    }
    return combined;
}

inline bool cached_name_matches(IUIAutomationElement* node, std::wstring_view expected) {
    BSTR name = nullptr;
    const bool matches = SUCCEEDED(node->get_CachedName(&name)) && name
        && std::wstring_view(name, SysStringLen(name)) == expected;
    SysFreeString(name);
    return matches;
}

inline bool control_in_settings_window(IUIAutomationTreeWalker* walker, ComPtr<IUIAutomationElement> element,
        HWND frame, HWND child, DWORD settings_pid, Clock::time_point deadline, bool strict_native = false) {
    for (unsigned depth = 0; depth < 24 && Clock::now() < deadline; ++depth) {
        UIA_HWND native = nullptr;
        if (FAILED(element->get_CurrentNativeWindowHandle(&native)) || (native == frame && frame != child)) {
            return false;
        }
        if (native) {
            const auto window = static_cast<HWND>(native);
            DWORD pid = 0;
            if ((window == child || IsChild(child, window))
                && GetWindowThreadProcessId(window, &pid)
                && pid == settings_pid && GetAncestor(window, GA_ROOT) == frame) {
                return true;
            }
            // A direct proof may cross windowless UIA nodes, but not a
            // conflicting native HWND before reaching the pinned content.
            if (strict_native || frame == child) {
                return false;
            }
        }
        ComPtr<IUIAutomationElement> parent;
        if (FAILED(walker->GetParentElement(element.Get(), parent.GetAddressOf())) || !parent) {
            return false;
        }
        element = std::move(parent);
    }
    return false;
}

struct TextSizeControls {
    ComPtr<IUIAutomationElement> slider;
    ComPtr<IUIAutomationElement> apply;
    bool include_automation_id = false;
};

inline std::optional<TextSizeControls> discover_controls(HWND window, DWORD root_pid, DWORD settings_pid,
        HWND verified_content = nullptr, Clock::time_point deadline = Clock::time_point::max(),
        bool require_visible = true) {
    ComPtr<IUIAutomation2> automation;
    ComPtr<IUIAutomationElement> root;
    ComPtr<IUIAutomationCacheRequest> cache;
    int owner = 0;
    if (FAILED(CoCreateInstance(__uuidof(CUIAutomation8), nullptr, CLSCTX_INPROC_SERVER,
            IID_PPV_ARGS(automation.GetAddressOf()))) || !automation
        || FAILED(automation->put_ConnectionTimeout(1000))
        || FAILED(automation->put_TransactionTimeout(1000))
        || FAILED(automation->put_AutoSetFocus(FALSE))
        || FAILED(automation->ElementFromHandle(window, root.GetAddressOf())) || !root
        || FAILED(root->get_CurrentProcessId(&owner)) || static_cast<DWORD>(owner) != root_pid
        || FAILED(automation->CreateCacheRequest(cache.GetAddressOf())) || !cache) {
        return std::nullopt;
    }
    const bool scoped = verified_content != nullptr;
    if (!scoped && root_pid != settings_pid) {
        return std::nullopt;
    }
    ComPtr<IUIAutomationTreeWalker> walker;
    if (scoped) {
        UIA_HWND actual = nullptr;
        if (FAILED(root->get_CurrentNativeWindowHandle(&actual)) || actual != window
            || FAILED(automation->get_RawViewWalker(walker.GetAddressOf())) || !walker
            || (require_visible && FAILED(cache->AddProperty(UIA_IsOffscreenPropertyId)))) {
            return std::nullopt;
        }
    } else if (FAILED(cache->AddProperty(UIA_AutomationIdPropertyId))) {
        return std::nullopt;
    }
    for (const auto property : {UIA_ProcessIdPropertyId, UIA_ControlTypePropertyId,
            UIA_NamePropertyId, UIA_IsEnabledPropertyId, UIA_IsRangeValuePatternAvailablePropertyId,
            UIA_IsInvokePatternAvailablePropertyId, UIA_RangeValueValuePropertyId,
            UIA_RangeValueMinimumPropertyId, UIA_RangeValueMaximumPropertyId,
            UIA_RangeValueSmallChangePropertyId, UIA_RangeValueIsReadOnlyPropertyId}) {
        if (FAILED(cache->AddProperty(property))) {
            return std::nullopt;
        }
    }
    const auto slider = exact_control(automation.Get(), UIA_SliderControlTypeId, L"Text size");
    const auto apply = exact_control(automation.Get(), UIA_ButtonControlTypeId, L"Apply");
    ComPtr<IUIAutomationCondition> condition;
    if (!slider || !apply
        || FAILED(automation->CreateOrCondition(slider.Get(), apply.Get(), condition.GetAddressOf()))
        || !condition) {
        return std::nullopt;
    }
    ComPtr<IUIAutomationElementArray> elements;
    int length = 0;
    if (FAILED(root->FindAllBuildCache(TreeScope_Descendants, condition.Get(), cache.Get(),
            elements.GetAddressOf())) || !elements || FAILED(elements->get_Length(&length))
        || length != 2) {
        return std::nullopt;
    }
    TextSizeControls controls;
    controls.include_automation_id = !scoped;
    for (int index = 0; index < length; ++index) {
        ComPtr<IUIAutomationElement> node;
        CONTROLTYPEID control = 0;
        if (FAILED(elements->GetElement(index, node.GetAddressOf())) || !node
            || FAILED(node->get_CachedProcessId(&owner)) || static_cast<DWORD>(owner) != settings_pid
            || FAILED(node->get_CachedControlType(&control))) {
            return std::nullopt;
        }
        BOOL offscreen = TRUE;
        if (scoped && ((require_visible && (FAILED(node->get_CachedIsOffscreen(&offscreen)) || offscreen))
            || !control_in_settings_window(walker.Get(), node, window, verified_content, settings_pid,
                deadline, root_pid == settings_pid))) {
            return std::nullopt;
        }
        const bool is_slider = control == UIA_SliderControlTypeId;
        auto& element = is_slider ? controls.slider : controls.apply;
        if (element || (!is_slider && control != UIA_ButtonControlTypeId)
            || !cached_name_matches(node.Get(), is_slider ? L"Text size" : L"Apply")) {
            return std::nullopt;
        }
        element = std::move(node);
    }
    if (!controls.slider || !controls.apply || Clock::now() >= deadline) {
        return std::nullopt;
    }
    return controls;
}

struct LiveControls {
    ComPtr<IUIAutomationRangeValuePattern> range;
    ComPtr<IUIAutomationInvokePattern> apply;
    double value = 0;
    double minimum = 0;
    double maximum = 0;
    BOOL apply_enabled = FALSE;
};

inline bool current_settings_control(IUIAutomationElement& element, DWORD pid, bool require_visible) {
    int provider = 0;
    BOOL offscreen = TRUE;
    return SUCCEEDED(element.get_CurrentProcessId(&provider)) && static_cast<DWORD>(provider) == pid
        && (!require_visible || (SUCCEEDED(element.get_CurrentIsOffscreen(&offscreen)) && !offscreen));
}

struct LiveSettingsScope {
    const LiveSettingsRoute& route;
    const LiveSettingsWindow& window;
    bool require_visible = true;

    bool verified() const {
        if (const auto* original = std::get_if<OriginalSettingsWindow>(&window)) {
            return original_settings_window_verified(route.owner, *original);
        }
        if (const auto* successor = std::get_if<SuccessorSettingsWindow>(&window)) {
            return same_settings_successor(*successor,
                sample_settings_successor(route.owner, route.preexisting, successor->original));
        }
        const auto sample = sample_hosted_frame(route.owner, route.preexisting);
        return sample.frame && std::get<HostedSettingsFrame>(window).same_as(*sample.frame);
    }

    std::optional<LiveControls> controls() const {
        const auto deadline = Clock::now() + std::chrono::seconds(2);
        if (!verified()) {
            return std::nullopt;
        }
        const auto original = std::get_if<OriginalSettingsWindow>(&window);
        const auto successor = std::get_if<SuccessorSettingsWindow>(&window);
        const auto direct = successor ? &successor->replacement : original;
        const auto broker = std::get_if<HostedSettingsFrame>(&window);
        const auto hwnd = direct ? direct->window : broker->window;
        const auto content = successor ? successor->original.window : (original ? original->window : broker->child);
        const auto settings_pid = route.owner.pid;
        const auto nodes = discover_controls(hwnd, direct ? settings_pid : broker->pid,
            settings_pid, content, deadline, require_visible);
        LiveControls result;
        BOOL enabled = FALSE, read_only = TRUE;
        if (!nodes || !current_settings_control(*nodes->slider.Get(), settings_pid, require_visible)
            || !current_settings_control(*nodes->apply.Get(), settings_pid, require_visible)
            || FAILED(nodes->slider->get_CurrentIsEnabled(&enabled)) || !enabled
            || FAILED(nodes->slider->GetCurrentPatternAs(UIA_RangeValuePatternId,
                IID_PPV_ARGS(result.range.GetAddressOf()))) || !result.range
            || FAILED(result.range->get_CurrentIsReadOnly(&read_only)) || read_only
            || FAILED(result.range->get_CurrentValue(&result.value))
            || FAILED(result.range->get_CurrentMinimum(&result.minimum))
            || FAILED(result.range->get_CurrentMaximum(&result.maximum))
            || !std::isfinite(result.value) || !std::isfinite(result.minimum) || !std::isfinite(result.maximum)
            || result.minimum > result.value || result.value > result.maximum
            || FAILED(nodes->apply->get_CurrentIsEnabled(&result.apply_enabled))
            || FAILED(nodes->apply->GetCurrentPatternAs(UIA_InvokePatternId,
                IID_PPV_ARGS(result.apply.GetAddressOf()))) || !result.apply
            || !verified() || Clock::now() >= deadline) {
            return std::nullopt;
        }
        return result;
    }
};

} // namespace freely::text_size
