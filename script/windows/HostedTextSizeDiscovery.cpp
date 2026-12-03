#include <windows.h>
#include <appmodel.h>
#include <oleauto.h>
#include <shellapi.h>
#include <shobjidl.h>
#include <tlhelp32.h>
#include <uiautomation.h>
#include <wrl/client.h>

#include <array>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cwchar>
#include <initializer_list>
#include <iterator>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <utility>

namespace {

using Microsoft::WRL::ComPtr;
using Handle = std::unique_ptr<void, decltype(&CloseHandle)>;
using Clock = std::chrono::steady_clock;
constexpr wchar_t settings_uri[] = L"ms-settings:easeofaccess-display";
constexpr DWORD identity_capacity = 130;

struct LaunchChecks {
    std::optional<bool> shell_succeeded;
    std::optional<bool> handle_returned;
    std::optional<bool> process_alive;
    std::optional<bool> same_session;
    std::optional<bool> created_after_launch;
    std::optional<bool> settings_image;
    std::optional<bool> packaged_activation_succeeded;
    std::optional<bool> application_identity_matches;
    std::optional<bool> uri_navigation_succeeded;
    std::optional<bool> navigation_window_repinned;
    std::optional<bool> hosted_frame_verified;
};

const char* json_bool(std::optional<bool> value) {
    return value.has_value() ? (*value ? "true" : "false") : "null";
}

int report(const LaunchChecks& checks, const char* status, const char* reason,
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

bool input_desktop_available() {
    const auto input = OpenInputDesktop(0, FALSE, DESKTOP_READOBJECTS);
    if (!input) {
        return false;
    }
    wchar_t input_name[256]{};
    wchar_t thread_name[256]{};
    DWORD needed = 0;
    const auto thread_desktop = GetThreadDesktop(GetCurrentThreadId());
    const bool same = thread_desktop
        && GetUserObjectInformationW(input, UOI_NAME, input_name,
            static_cast<DWORD>(sizeof(input_name)), &needed)
        && GetUserObjectInformationW(thread_desktop, UOI_NAME, thread_name,
            static_cast<DWORD>(sizeof(thread_name)), &needed)
        && std::wstring_view(input_name) == thread_name;
    CloseDesktop(input);
    return same;
}

std::optional<bool> preexisting_settings(DWORD session) {
    const auto snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (snapshot == INVALID_HANDLE_VALUE) {
        return std::nullopt;
    }
    const Handle processes(snapshot, CloseHandle);
    PROCESSENTRY32W item{};
    item.dwSize = static_cast<DWORD>(sizeof(item));
    if (!Process32FirstW(processes.get(), &item)) {
        return std::nullopt;
    }
    do {
        if (_wcsicmp(item.szExeFile, L"SystemSettings.exe") == 0) {
            DWORD owner_session = 0;
            if (!ProcessIdToSessionId(item.th32ProcessID, &owner_session)) {
                return std::nullopt;
            }
            if (owner_session == session) {
                return true;
            }
        }
    } while (Process32NextW(processes.get(), &item));
    return GetLastError() == ERROR_NO_MORE_FILES ? std::optional<bool>(false) : std::nullopt;
}

bool is_new_system_settings(HANDLE process, DWORD session, FILETIME launched_at, LaunchChecks& checks) {
    checks.process_alive = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
    DWORD owner_session = 0;
    if (!*checks.process_alive || !ProcessIdToSessionId(GetProcessId(process), &owner_session)) {
        return false;
    }
    checks.same_session = owner_session == session;
    if (!*checks.same_session) {
        return false;
    }
    FILETIME created{}, exited{}, kernel{}, user{};
    if (GetProcessTimes(process, &created, &exited, &kernel, &user)) {
        checks.created_after_launch = CompareFileTime(&created, &launched_at) >= 0;
    }
    wchar_t windows[MAX_PATH]{};
    const auto length = GetWindowsDirectoryW(windows, MAX_PATH);
    if (!length || length >= MAX_PATH) {
        return false;
    }
    const std::wstring expected = std::wstring(windows, length) +
        L"\\ImmersiveControlPanel\\SystemSettings.exe";
    wchar_t image[MAX_PATH]{};
    DWORD capacity = MAX_PATH;
    if (QueryFullProcessImageNameW(process, 0, image, &capacity)) {
        checks.settings_image = CompareStringOrdinal(image, -1, expected.c_str(), -1, TRUE) == CSTR_EQUAL;
    }
    return checks.created_after_launch.value_or(false) && checks.settings_image.value_or(false);
}

bool environment_equals(const wchar_t* name, std::wstring_view expected) {
    wchar_t value[32]{};
    const auto length = GetEnvironmentVariableW(name, value, static_cast<DWORD>(std::size(value)));
    return length == expected.size() && std::wstring_view(value, length) == expected;
}

std::wstring read_packaged_identity() {
    wchar_t line[identity_capacity + 2]{};
    if (!std::fgetws(line, static_cast<int>(std::size(line)), stdin)) {
        return {};
    }
    std::wstring_view identity(line);
    if (identity.empty() || identity.back() != L'\n') {
        return {};
    }
    identity.remove_suffix(1);
    if (!identity.empty() && identity.back() == L'\r') {
        identity.remove_suffix(1);
    }
    const auto separator = identity.find(L'!');
    constexpr std::wstring_view allowed =
        L"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-";
    if (separator == std::wstring_view::npos || separator == 0 || separator + 1 == identity.size()
        || identity.size() >= identity_capacity
        || identity.substr(0, separator).find_first_not_of(allowed) != std::wstring_view::npos
        || identity.substr(separator + 1).find_first_not_of(allowed) != std::wstring_view::npos) {
        return {};
    }
    return std::wstring(identity);
}

Handle launch_packaged_settings(const std::wstring& identity, LaunchChecks& checks) {
    checks.packaged_activation_succeeded = false;
    ComPtr<IApplicationActivationManager> manager;
    DWORD pid = 0;
    if (FAILED(CoCreateInstance(__uuidof(ApplicationActivationManager), nullptr, CLSCTX_LOCAL_SERVER,
            IID_PPV_ARGS(manager.GetAddressOf()))) || !manager
        || manager->ActivateApplication(identity.c_str(), nullptr, AO_NOERRORUI, &pid) != S_OK || !pid) {
        return Handle(nullptr, CloseHandle);
    }
    checks.packaged_activation_succeeded = true;
    return Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid), CloseHandle);
}

bool matches_application_identity(HANDLE process, const std::wstring& identity) {
    wchar_t actual[identity_capacity]{};
    UINT32 length = identity_capacity;
    return GetApplicationUserModelId(process, &length, actual) == ERROR_SUCCESS && identity == actual;
}

SHELLEXECUTEINFOW settings_uri_request(ULONG mask) {
    SHELLEXECUTEINFOW request{};
    request.cbSize = static_cast<DWORD>(sizeof(request));
    request.fMask = mask | SEE_MASK_FLAG_NO_UI;
    request.lpFile = settings_uri;
    request.nShow = SW_SHOWNORMAL;
    return request;
}

struct VisibleWindows {
    DWORD pid;
    HWND window = nullptr;
    DWORD thread = 0;
    unsigned count = 0;
    bool enumerated = false;
    bool include_iconic = false;
};

BOOL CALLBACK collect_window(HWND window, LPARAM context) {
    auto& found = *reinterpret_cast<VisibleWindows*>(context);
    DWORD owner = 0;
    const DWORD thread = GetWindowThreadProcessId(window, &owner);
    if (thread && owner == found.pid
        && IsWindowVisible(window) && (found.include_iconic || !IsIconic(window))) {
        found.window = window;
        found.thread = thread;
        ++found.count;
    }
    return TRUE;
}

VisibleWindows visible_windows(DWORD pid, bool include_iconic = false) {
    VisibleWindows found{pid};
    found.include_iconic = include_iconic;
    found.enumerated = EnumWindows(collect_window, reinterpret_cast<LPARAM>(&found)) != FALSE;
    if (!found.enumerated) {
        found.count = 0;
    }
    return found;
}

bool exact_window(HANDLE process, DWORD pid, HWND window, DWORD expected_thread = 0) {
    if (WaitForSingleObject(process, 0) != WAIT_TIMEOUT) {
        return false;
    }
    DWORD owner = 0;
    const DWORD thread = GetWindowThreadProcessId(window, &owner);
    return thread && owner == pid && (!expected_thread || thread == expected_thread);
}

bool exact_visible_window(HANDLE process, DWORD pid, HWND window, DWORD expected_thread = 0) {
    return exact_window(process, pid, window, expected_thread) && IsWindowVisible(window) && !IsIconic(window);
}

HWND wait_for_settings_window(HANDLE process, DWORD pid) {
    const auto deadline = Clock::now() + std::chrono::seconds(8);
    do {
        const auto found = visible_windows(pid);
        if (found.count != 0) {
            return found.count == 1 && exact_visible_window(process, pid, found.window)
                ? found.window : nullptr;
        }
        Sleep(100);
    } while (Clock::now() < deadline && WaitForSingleObject(process, 0) == WAIT_TIMEOUT);
    return nullptr;
}

struct PackagedSettingsOwner {
    HANDLE process;
    DWORD pid;
    DWORD session;
    FILETIME launched_at;
    const std::wstring& identity;

    bool verified() const {
        LaunchChecks current;
        return GetProcessId(process) == pid
            && is_new_system_settings(process, session, launched_at, current)
            && matches_application_identity(process, identity)
            && input_desktop_available();
    }
};

const char* replacement_blocker(HWND original, DWORD original_thread, DWORD pid) {
    DWORD owner = 0;
    const DWORD thread = GetWindowThreadProcessId(original, &owner);
    if (thread && (owner != pid || thread != original_thread)) {
        return "postNavigationOriginalWindowReassigned";
    }
    return thread && IsWindowVisible(original) ? "postNavigationOriginalWindowStillVisible" : nullptr;
}

struct NavigationWindow {
    HWND window;
    DWORD thread;
    const char* reason;
};

NavigationWindow wait_for_navigated_window(const PackagedSettingsOwner& owner,
        HWND original, DWORD original_thread, Clock::time_point deadline) {
    HWND previous = nullptr;
    DWORD previous_thread = 0;
    bool saw_replacement = false;
    while (Clock::now() < deadline) {
        if (!owner.verified()) {
            return {nullptr, 0, "postNavigationProcessUnverified"};
        }
        const auto found = visible_windows(owner.pid);
        if (!found.enumerated || found.count > 1) {
            return {nullptr, 0, found.enumerated ? "postNavigationWindowsAmbiguous"
                                               : "postNavigationEnumerationUnavailable"};
        }
        if (found.count == 1 && exact_visible_window(owner.process, owner.pid, found.window, found.thread)) {
            if (found.window == original && found.thread == original_thread) {
                return {original, original_thread, nullptr};
            }
            if (const auto reason = replacement_blocker(original, original_thread, owner.pid)) {
                return {nullptr, 0, reason};
            }
            if (found.window == previous && found.thread == previous_thread) {
                return {found.window, found.thread, nullptr};
            }
            previous = found.window;
            previous_thread = found.thread;
            saw_replacement = true;
        } else {
            previous = nullptr;
            previous_thread = 0;
        }
        Sleep(100);
    }
    return {nullptr, 0, saw_replacement ? "postNavigationReplacementUnstable" : "postNavigationWindowUnavailable"};
}

bool packaged_close_confirmed(const PackagedSettingsOwner& owner, HWND window) {
    const DWORD process_state = WaitForSingleObject(owner.process, 0);
    if (process_state == WAIT_OBJECT_0) {
        return true;
    }
    if (process_state != WAIT_TIMEOUT || !owner.verified()) {
        return false;
    }
    DWORD pid = 0;
    if (GetWindowThreadProcessId(window, &pid)) {
        return false;
    }
    const auto remaining = visible_windows(owner.pid, true);
    return remaining.enumerated && remaining.count == 0;
}

struct WindowSnapshot {
    std::array<HWND, 512> windows{};
    size_t count = 0;
    bool complete = false;

    bool contains(HWND target) const {
        for (size_t i = 0; i < count; ++i) {
            if (windows[i] == target) {
                return true;
            }
        }
        return false;
    }
};

BOOL CALLBACK snapshot_window(HWND window, LPARAM context) {
    auto& snapshot = *reinterpret_cast<WindowSnapshot*>(context);
    if (snapshot.count == snapshot.windows.size()) {
        return FALSE;
    }
    snapshot.windows[snapshot.count++] = window;
    return TRUE;
}

WindowSnapshot top_level_windows() {
    WindowSnapshot snapshot;
    snapshot.complete = EnumWindows(snapshot_window, reinterpret_cast<LPARAM>(&snapshot)) != FALSE;
    return snapshot;
}

bool window_class_is(HWND window, std::wstring_view expected) {
    wchar_t actual[64]{};
    const auto length = GetClassNameW(window, actual, static_cast<int>(std::size(actual)));
    return length > 0 && std::wstring_view(actual, static_cast<size_t>(length)) == expected;
}

struct SettingsChildren {
    HWND frame;
    DWORD settings_pid;
    HWND child = nullptr;
    DWORD thread = 0;
    unsigned inspected = 0;
    bool ambiguous = false;
};

BOOL CALLBACK collect_settings_child(HWND window, LPARAM context) {
    auto& children = *reinterpret_cast<SettingsChildren*>(context);
    if (++children.inspected > 256) {
        children.ambiguous = true;
        return FALSE;
    }
    DWORD pid = 0;
    const auto thread = GetWindowThreadProcessId(window, &pid);
    if (thread && pid == children.settings_pid
        && window_class_is(window, L"Windows.UI.Core.CoreWindow")
        && GetAncestor(window, GA_ROOT) == children.frame) {
        if (children.child) {
            children.ambiguous = true;
            return FALSE;
        }
        children.child = window;
        children.thread = thread;
    }
    return TRUE;
}

bool is_system_frame_host(HANDLE process, DWORD session) {
    DWORD process_session = 0;
    if (!ProcessIdToSessionId(GetProcessId(process), &process_session) || process_session != session) {
        return false;
    }
    wchar_t system[MAX_PATH]{};
    const auto length = GetSystemDirectoryW(system, MAX_PATH);
    if (!length || length >= MAX_PATH) {
        return false;
    }
    const std::wstring expected = std::wstring(system, length) + L"\\ApplicationFrameHost.exe";
    wchar_t image[MAX_PATH]{};
    DWORD capacity = MAX_PATH;
    return QueryFullProcessImageNameW(process, 0, image, &capacity)
        && CompareStringOrdinal(image, -1, expected.c_str(), -1, TRUE) == CSTR_EQUAL;
}

struct HostedSettingsFrame {
    HWND window;
    DWORD thread;
    DWORD pid;
    HWND child;
    DWORD child_thread;
    Handle host_process;

    bool same_as(const HostedSettingsFrame& other) const {
        return window == other.window && thread == other.thread && pid == other.pid
            && child == other.child && child_thread == other.child_thread
            && exact_visible_window(host_process.get(), pid, window, thread);
    }
};

struct HostedFrameSample {
    std::optional<HostedSettingsFrame> frame;
    const char* reason = nullptr;
};

HostedFrameSample sample_hosted_frame(const PackagedSettingsOwner& owner,
        const WindowSnapshot& preexisting) {
    if (!owner.verified()) {
        return {std::nullopt, "hostedSettingsProcessUnverified"};
    }
    const auto direct = visible_windows(owner.pid, true);
    const auto snapshot = top_level_windows();
    if (!preexisting.complete || !direct.enumerated || !snapshot.complete) {
        return {std::nullopt, "hostedFrameSnapshotUnavailable"};
    }
    if (direct.count != 0) {
        return {std::nullopt, "hostedFrameDirectWindowPresent"};
    }
    std::optional<HostedSettingsFrame> match;
    for (size_t i = 0; i < snapshot.count; ++i) {
        const auto window = snapshot.windows[i];
        if (!IsWindowVisible(window) || IsIconic(window)
            || !window_class_is(window, L"ApplicationFrameWindow")) {
            continue;
        }
        SettingsChildren children{window, owner.pid};
        EnumChildWindows(window, collect_settings_child, reinterpret_cast<LPARAM>(&children));
        if (children.ambiguous) {
            return {std::nullopt, "hostedFrameAmbiguous"};
        }
        if (!children.child) {
            continue;
        }
        if (match) {
            return {std::nullopt, "hostedFrameAmbiguous"};
        }
        if (preexisting.contains(window)) {
            return {std::nullopt, "hostedFramePreexisting"};
        }
        DWORD pid = 0;
        const auto thread = GetWindowThreadProcessId(window, &pid);
        if (!thread || !pid || pid == owner.pid) {
            return {std::nullopt, "hostedFrameOwnershipUnverified"};
        }
        Handle host(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid), CloseHandle);
        if (!host || GetProcessId(host.get()) != pid || !is_system_frame_host(host.get(), owner.session)
            || !exact_visible_window(host.get(), pid, window, thread)
            || !exact_window(owner.process, owner.pid, children.child, children.thread)
            || GetAncestor(children.child, GA_ROOT) != window) {
            return {std::nullopt, "hostedFrameOwnershipUnverified"};
        }
        match = HostedSettingsFrame{window, thread, pid, children.child, children.thread, std::move(host)};
    }
    return {std::move(match)};
}

std::string cached_json(IUIAutomationElement* node, PROPERTYID property, bool include_text) {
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

ComPtr<IUIAutomationCondition> exact_control(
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

bool cached_name_matches(IUIAutomationElement* node, std::wstring_view expected) {
    BSTR name = nullptr;
    const bool matches = SUCCEEDED(node->get_CachedName(&name)) && name
        && std::wstring_view(name, SysStringLen(name)) == expected;
    SysFreeString(name);
    return matches;
}

bool hosted_control_in_child(IUIAutomationTreeWalker* walker, ComPtr<IUIAutomationElement> element,
        HWND frame, HWND child, DWORD settings_pid) {
    for (unsigned depth = 0; depth < 24; ++depth) {
        UIA_HWND native = nullptr;
        if (FAILED(element->get_CurrentNativeWindowHandle(&native)) || native == frame) {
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
        }
        ComPtr<IUIAutomationElement> parent;
        if (FAILED(walker->GetParentElement(element.Get(), parent.GetAddressOf())) || !parent) {
            return false;
        }
        element = std::move(parent);
    }
    return false;
}

std::optional<std::string> discover_controls(HWND window, DWORD root_pid, DWORD settings_pid,
        HWND hosted_child = nullptr) {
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
    const bool hosted = root_pid != settings_pid;
    ComPtr<IUIAutomationTreeWalker> walker;
    if (hosted) {
        UIA_HWND actual = nullptr;
        if (!hosted_child || FAILED(root->get_CurrentNativeWindowHandle(&actual)) || actual != window
            || FAILED(automation->get_RawViewWalker(walker.GetAddressOf())) || !walker
            || FAILED(cache->AddProperty(UIA_IsOffscreenPropertyId))) {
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
    std::string slider_json, apply_json;
    for (int index = 0; index < length; ++index) {
        ComPtr<IUIAutomationElement> node;
        CONTROLTYPEID control = 0;
        if (FAILED(elements->GetElement(index, node.GetAddressOf())) || !node
            || FAILED(node->get_CachedProcessId(&owner)) || static_cast<DWORD>(owner) != settings_pid
            || FAILED(node->get_CachedControlType(&control))) {
            return std::nullopt;
        }
        BOOL offscreen = TRUE;
        if (hosted && (FAILED(node->get_CachedIsOffscreen(&offscreen)) || offscreen
            || !hosted_control_in_child(walker.Get(), node, window, hosted_child, settings_pid))) {
            return std::nullopt;
        }
        const bool is_slider = control == UIA_SliderControlTypeId;
        auto& json = is_slider ? slider_json : apply_json;
        if (!json.empty() || (!is_slider && control != UIA_ButtonControlTypeId)
            || !cached_name_matches(node.Get(), is_slider ? L"Text size" : L"Apply")) {
            return std::nullopt;
        }
        json += is_slider ? "{\"kind\":\"slider\",\"name\":\"Text size\""
                          : "{\"kind\":\"button\",\"name\":\"Apply\"";
        const auto property_json = [&](PROPERTYID property) {
            return cached_json(node.Get(), property, !hosted);
        };
        if (!hosted) {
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
    }
    return !slider_json.empty() && !apply_json.empty()
        ? std::optional<std::string>('[' + slider_json + ',' + apply_json + ']') : std::nullopt;
}

int observe_hosted_frame(LaunchChecks& checks, const PackagedSettingsOwner& owner,
        const WindowSnapshot& preexisting) {
    checks.hosted_frame_verified = false;
    const auto deadline = Clock::now() + std::chrono::seconds(2);
    std::optional<HostedSettingsFrame> previous;
    bool saw_frame = false;
    while (Clock::now() < deadline) {
        auto sample = sample_hosted_frame(owner, preexisting);
        if (sample.reason) {
            return report(checks, "noOp", sample.reason);
        }
        if (previous && sample.frame && previous->same_as(*sample.frame)) {
            if (FAILED(CoInitializeEx(nullptr, COINIT_MULTITHREADED))) {
                return report(checks, "noOp", "hostedFrameAutomationUnavailable");
            }
            const auto controls = discover_controls(previous->window, previous->pid, owner.pid, previous->child);
            CoUninitialize();
            const auto after = sample_hosted_frame(owner, preexisting);
            if (!after.frame || !previous->same_as(*after.frame)) {
                return report(checks, "noOp", after.reason ? after.reason : "hostedFrameChangedDuringRead");
            }
            checks.hosted_frame_verified = true;
            // The hosted frame belongs to the system broker. The disposable
            // runner can reclaim it without sending any window input here.
            return controls ? report(checks, "observed", "none", "notAttempted", *controls)
                            : report(checks, "noOp", "hostedFrameControlsUnavailableOrAmbiguous");
        }
        saw_frame = saw_frame || sample.frame.has_value();
        previous = std::move(sample.frame);
        Sleep(100);
    }
    return report(checks, "noOp", saw_frame ? "hostedFrameUnstable" : "hostedFrameUnavailable");
}

} // namespace

int wmain(int argc, wchar_t** argv) {
    LaunchChecks checks;
    const bool packaged = argc == 2 && std::wstring_view(argv[1]) == L"--packaged-launch";
    if (argc != 1 && !packaged) {
        return report(checks, "noOp", "unsupportedLaunchOption");
    }
    std::wstring identity;
    if (packaged) {
        if (!environment_equals(L"GITHUB_ACTIONS", L"true")
            || !environment_equals(L"RUNNER_ENVIRONMENT", L"github-hosted")) {
            return report(checks, "noOp", "packagedLaunchRequiresHostedRunner");
        }
        identity = read_packaged_identity();
        if (identity.empty()) {
            return report(checks, "noOp", "packageIdentityUnavailable");
        }
    }
    DWORD session = 0;
    if (!ProcessIdToSessionId(GetCurrentProcessId(), &session) || !session || !input_desktop_available()) {
        return report(checks, "noOp", "interactiveDesktopUnavailable");
    }
    const auto preexisting = preexisting_settings(session);
    if (!preexisting || *preexisting) {
        return report(checks, "noOp", preexisting ? "settingsAlreadyRunning" : "processSnapshotUnavailable");
    }
    // Exclude every preexisting HWND, including hidden frames that may be reused.
    const auto prelaunch_windows = packaged ? top_level_windows() : WindowSnapshot{};
    if (FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED))) {
        return report(checks, "noOp", "shellApartmentUnavailable");
    }
    FILETIME launched_at{};
    GetSystemTimeAsFileTime(&launched_at);
    Handle process(nullptr, CloseHandle);
    if (packaged) {
        process = launch_packaged_settings(identity, checks);
    } else {
        auto launch = settings_uri_request(SEE_MASK_NOCLOSEPROCESS);
        checks.shell_succeeded = ShellExecuteExW(&launch) != FALSE;
        process.reset(launch.hProcess);
    }
    CoUninitialize();
    checks.handle_returned = static_cast<bool>(process);
    const bool launched = packaged ? *checks.packaged_activation_succeeded : *checks.shell_succeeded;
    if (!launched && packaged) {
        return report(checks, "noOp", "packagedActivationUnavailable");
    }
    if (!launched || !process || !is_new_system_settings(process.get(), session, launched_at, checks)) {
        return report(checks, "noOp", launched ? "settingsOwnershipUnverified" : "settingsLaunchUnavailable");
    }

    const auto pid = GetProcessId(process.get());
    const PackagedSettingsOwner packaged_owner{process.get(), pid, session, launched_at, identity};
    HWND window = nullptr;
    DWORD window_thread = 0;
    if (packaged) {
        checks.application_identity_matches = matches_application_identity(process.get(), identity);
        if (!*checks.application_identity_matches) {
            return report(checks, "noOp", "packagedIdentityUnverified");
        }
        window = wait_for_settings_window(process.get(), pid);
        if (!window) {
            return report(checks, "noOp", "exactSettingsWindowUnavailable");
        }
        DWORD window_pid = 0;
        window_thread = GetWindowThreadProcessId(window, &window_pid);
        if (!window_thread || window_pid != pid) {
            return report(checks, "noOp", "exactSettingsWindowUnavailable");
        }
        checks.uri_navigation_succeeded = false;
        if (SUCCEEDED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED))) {
            const auto found = visible_windows(pid);
            if (found.count == 1 && found.window == window && packaged_owner.verified()
                && exact_visible_window(process.get(), pid, window, window_thread)) {
                auto navigation = settings_uri_request(0);
                checks.uri_navigation_succeeded = ShellExecuteExW(&navigation) != FALSE;
            }
            CoUninitialize();
        }
    }
    const HWND original_window = window;
    const DWORD original_thread = window_thread;
    std::optional<std::string> controls;
    const bool navigated = !packaged || *checks.uri_navigation_succeeded;
    const char* navigation_issue = nullptr;
    if (packaged && navigated) {
        checks.navigation_window_repinned = false;
    }
    const bool automation_ready = SUCCEEDED(CoInitializeEx(nullptr, COINIT_MULTITHREADED));
    const auto deadline = Clock::now() + std::chrono::seconds(8);
    while (navigated && Clock::now() < deadline && WaitForSingleObject(process.get(), 0) == WAIT_TIMEOUT) {
        const auto found = visible_windows(pid);
        if (packaged) {
            if (!found.enumerated || found.count > 1) {
                navigation_issue = found.enumerated ? "postNavigationWindowsAmbiguous"
                                                    : "postNavigationEnumerationUnavailable";
                break;
            }
            if (found.count != 1 || found.window != window || found.thread != window_thread) {
                if (window != original_window) {
                    navigation_issue = "postNavigationRepinnedWindowChanged";
                    break;
                }
                const auto selected = wait_for_navigated_window(
                    packaged_owner, original_window, original_thread, deadline);
                if (!selected.window) {
                    navigation_issue = selected.reason;
                    break;
                }
                window = selected.window;
                window_thread = selected.thread;
                checks.navigation_window_repinned = window != original_window;
                continue;
            }
        } else if (found.count > 1 || (window && found.window && window != found.window)) {
            break;
        }
        if (found.count == 1) {
            window = found.window;
            if (automation_ready && exact_visible_window(process.get(), pid, window, window_thread)) {
                controls = discover_controls(window, pid, pid);
                if (controls) {
                    break;
                }
            }
        }
        Sleep(100);
    }
    if (automation_ready) {
        CoUninitialize();
    }
    if (navigation_issue) {
        if (packaged && navigated && std::string_view(navigation_issue) == "postNavigationWindowUnavailable") {
            return observe_hosted_frame(checks, packaged_owner, prelaunch_windows);
        }
        return report(checks, "noOp", navigation_issue);
    }
    if (packaged && !packaged_owner.verified()) {
        return report(checks, "noOp", navigated ? "postNavigationProcessUnverified" : "settingsOwnershipUnverified");
    }
    if (packaged && window != original_window) {
        if (const auto reason = replacement_blocker(original_window, original_thread, pid)) {
            return report(checks, "noOp", reason);
        }
    }
    const auto remaining = visible_windows(pid);
    if (!window || remaining.count != 1 || remaining.window != window
        || !exact_visible_window(process.get(), pid, window, window_thread)) {
        if (packaged && navigated) {
            const auto reason = !remaining.enumerated ? "postNavigationEnumerationUnavailable"
                : remaining.count > 1 ? "postNavigationWindowsAmbiguous" : "postNavigationPinnedWindowUnavailable";
            return report(checks, "noOp", reason);
        }
        return report(checks, "noOp", "exactSettingsWindowUnavailable");
    }
    if (!PostMessageW(window, WM_CLOSE, 0, 0)) {
        return report(checks, "failed", "settingsCloseRejected", "closeFailed", controls.value_or("[]"));
    }
    const auto close_deadline = Clock::now() + std::chrono::seconds(4);
    const auto closed = [&]() {
        return packaged ? packaged_close_confirmed(packaged_owner, window)
                        : !exact_window(process.get(), pid, window);
    };
    while (!closed() && Clock::now() < close_deadline) {
        Sleep(100);
    }
    if (!closed()) {
        return report(checks, "failed", "settingsCloseUnconfirmed", "closeFailed", controls.value_or("[]"));
    }
    if (!navigated) {
        return report(checks, "noOp", "settingsNavigationUnavailable", "closed");
    }
    return controls ? report(checks, "observed", "none", "closed", *controls)
                    : report(checks, "noOp", "textSizeControlsUnavailableOrAmbiguous", "closed");
}
