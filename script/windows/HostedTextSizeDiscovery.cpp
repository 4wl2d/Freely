#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <appmodel.h>
#include <oleauto.h>
#include <roapi.h>
#include <shellapi.h>
#include <shobjidl.h>
#include <tlhelp32.h>
#include <uiautomation.h>
#include <windows.ui.viewmanagement.h>
#include <wrl/client.h>

#ifdef _MSC_VER
#pragma comment(lib, "runtimeobject.lib")
#endif

#include <algorithm>
#include <array>
#include <cerrno>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cwchar>
#include <initializer_list>
#include <iterator>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <variant>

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

bool control_in_settings_window(IUIAutomationTreeWalker* walker, ComPtr<IUIAutomationElement> element,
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
    std::string evidence;
};

std::optional<TextSizeControls> discover_controls(HWND window, DWORD root_pid, DWORD settings_pid,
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
        if (scoped && ((require_visible && (FAILED(node->get_CachedIsOffscreen(&offscreen)) || offscreen))
            || !control_in_settings_window(walker.Get(), node, window, verified_content, settings_pid,
                deadline, root_pid == settings_pid))) {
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
            return cached_json(node.Get(), property, !scoped);
        };
        if (!scoped) {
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
        auto& element = is_slider ? controls.slider : controls.apply;
        element = std::move(node);
    }
    if (slider_json.empty() || apply_json.empty() || Clock::now() >= deadline) {
        return std::nullopt;
    }
    controls.evidence = '[' + slider_json + ',' + apply_json + ']';
    return controls;
}

HostedFrameSample wait_for_hosted_frame(const PackagedSettingsOwner& owner,
        const WindowSnapshot& preexisting, Clock::time_point deadline) {
    std::optional<HostedSettingsFrame> previous;
    bool saw_frame = false;
    while (Clock::now() < deadline) {
        auto sample = sample_hosted_frame(owner, preexisting);
        if (sample.reason) {
            return sample;
        }
        if (previous && sample.frame && previous->same_as(*sample.frame)) {
            return {std::move(previous)};
        }
        saw_frame = saw_frame || sample.frame.has_value();
        previous = std::move(sample.frame);
        Sleep(100);
    }
    return {std::nullopt, saw_frame ? "hostedFrameUnstable" : "hostedFrameUnavailable"};
}

int observe_hosted_frame(LaunchChecks& checks, const PackagedSettingsOwner& owner,
        const WindowSnapshot& preexisting) {
    checks.hosted_frame_verified = false;
    const auto pinned = wait_for_hosted_frame(owner, preexisting, Clock::now() + std::chrono::seconds(2));
    if (!pinned.frame) {
        return report(checks, "noOp", pinned.reason);
    }
    if (FAILED(CoInitializeEx(nullptr, COINIT_MULTITHREADED))) {
        return report(checks, "noOp", "hostedFrameAutomationUnavailable");
    }
    const auto& frame = *pinned.frame;
    std::optional<std::string> evidence;
    if (auto controls = discover_controls(frame.window, frame.pid, owner.pid, frame.child)) {
        evidence = std::move(controls->evidence);
    }
    CoUninitialize();
    const auto after = sample_hosted_frame(owner, preexisting);
    if (!after.frame || !frame.same_as(*after.frame)) {
        return report(checks, "noOp", after.reason ? after.reason : "hostedFrameChangedDuringRead");
    }
    checks.hosted_frame_verified = true;
    // Reclaiming the verified broker frame is the disposable VM's responsibility.
    return evidence ? report(checks, "observed", "none", "notAttempted", *evidence)
                    : report(checks, "noOp", "hostedFrameControlsUnavailableOrAmbiguous");
}

struct LiveScaleRequest {
    HWND window;
    DWORD pid;
    ULONGLONG created;
    std::wstring image;
    std::wstring receipt;
};

std::optional<ULONGLONG> decimal_argument(const wchar_t* value) {
    const std::wstring_view text(value);
    if (text.empty() || text.find_first_not_of(L"0123456789") != std::wstring_view::npos) {
        return std::nullopt;
    }
    errno = 0;
    wchar_t* end = nullptr;
    const auto parsed = std::wcstoull(value, &end, 10);
    return errno == 0 && end == value + text.size() && parsed != 0
        ? std::optional<ULONGLONG>(parsed) : std::nullopt;
}

std::optional<LiveScaleRequest> parse_live_scale_request(wchar_t** argv) {
    const auto hwnd = decimal_argument(argv[2]);
    const auto pid = decimal_argument(argv[3]);
    const auto created = decimal_argument(argv[4]);
    if (!hwnd || static_cast<ULONGLONG>(static_cast<std::uintptr_t>(*hwnd)) != *hwnd
        || !pid || *pid > MAXDWORD || !created || !*argv[5] || !*argv[6]) {
        return std::nullopt;
    }
    return LiveScaleRequest{reinterpret_cast<HWND>(static_cast<std::uintptr_t>(*hwnd)),
        static_cast<DWORD>(*pid), *created, argv[5], argv[6]};
}

bool native_arm64(HANDLE process) {
    USHORT image = 0, system = 0;
    return IsWow64Process2(process, &image, &system)
        && image == IMAGE_FILE_MACHINE_UNKNOWN && system == IMAGE_FILE_MACHINE_ARM64;
}

struct PanelGeometry {
    HMONITOR monitor;
    UINT dpi;
    LONG width;
    LONG height;
};

struct CompactPanelPin {
    const LiveScaleRequest& request;
    Handle process;
    DWORD thread;
    DWORD session;

    bool verified() const {
        DWORD process_session = 0;
        FILETIME created{}, exited{}, kernel{}, user{};
        wchar_t image[MAX_PATH]{};
        DWORD capacity = MAX_PATH;
        if (GetProcessId(process.get()) != request.pid
            || !ProcessIdToSessionId(request.pid, &process_session) || process_session != session
            || !GetProcessTimes(process.get(), &created, &exited, &kernel, &user)
            || !QueryFullProcessImageNameW(process.get(), 0, image, &capacity)
            || CompareStringOrdinal(image, -1, request.image.c_str(), -1, TRUE) != CSTR_EQUAL) {
            return false;
        }
        ULARGE_INTEGER start{};
        start.LowPart = created.dwLowDateTime;
        start.HighPart = created.dwHighDateTime;
        return start.QuadPart == request.created && GetAncestor(request.window, GA_ROOT) == request.window
            && exact_visible_window(process.get(), request.pid, request.window, thread);
    }

    std::optional<PanelGeometry> measure() const {
        if (!verified()) {
            return std::nullopt;
        }
        const auto monitor = MonitorFromWindow(request.window, MONITOR_DEFAULTTONULL);
        const auto dpi = GetDpiForWindow(request.window);
        RECT rect{};
        if (!monitor || !dpi || !GetClientRect(request.window, &rect)
            || rect.left != 0 || rect.top != 0 || rect.right <= 0 || rect.bottom <= 0
            || !verified()) {
            return std::nullopt;
        }
        return PanelGeometry{monitor, dpi, rect.right, rect.bottom};
    }
};

std::optional<CompactPanelPin> pin_compact_panel(const LiveScaleRequest& request, DWORD session) {
    DWORD creator = 0;
    const auto thread = GetWindowThreadProcessId(request.window, &creator);
    Handle process(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, request.pid), CloseHandle);
    if (!thread || creator != request.pid || !process || !native_arm64(process.get())) {
        return std::nullopt;
    }
    CompactPanelPin panel{request, std::move(process), thread, session};
    return panel.verified() ? std::optional<CompactPanelPin>(std::move(panel)) : std::nullopt;
}

struct ScaleSample {
    double slider;
    double factor;
    PanelGeometry panel;
};

std::string scale_sample_json(const std::optional<ScaleSample>& sample) {
    if (!sample) {
        return "null";
    }
    return "{\"sliderValue\":" + std::to_string(sample->slider)
        + ",\"winrtFactor\":" + std::to_string(sample->factor)
        + ",\"dpi\":" + std::to_string(sample->panel.dpi)
        + ",\"clientWidth\":" + std::to_string(sample->panel.width)
        + ",\"clientHeight\":" + std::to_string(sample->panel.height) + '}';
}

enum class OriginalWindowState {
    process_unverified,
    enumeration_unavailable,
    missing,
    owner_changed,
    thread_changed,
    not_top_level,
    hidden,
    minimized,
    visible,
};

const char* original_window_state_name(OriginalWindowState state) {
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

struct OriginalWindowObservation {
    OriginalWindowState state;
    std::optional<unsigned> visible_count;
    bool original_only = false;
};

struct DirectWindowObservation {
    OriginalWindowObservation first;
    OriginalWindowObservation second;
    bool stable_alternate;
    bool stable_alternate_is_original_root;
};

std::string direct_window_observation_json(const std::optional<DirectWindowObservation>& observed) {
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

bool write_live_scale_evidence(const std::wstring& path, const LiveScaleEvidence& evidence) {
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

int finish_live_scale(const LiveScaleRequest& request, const LiveScaleEvidence& evidence) {
    return write_live_scale_evidence(request.receipt, evidence)
        && std::string_view(evidence.status) == "observed" ? 0 : 1;
}

struct WinRtApartment {
    HRESULT result = RoInitialize(RO_INIT_MULTITHREADED);
    ~WinRtApartment() {
        if (SUCCEEDED(result)) {
            RoUninitialize();
        }
    }
};

struct PerMonitorDpi {
    DPI_AWARENESS_CONTEXT previous =
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    ~PerMonitorDpi() {
        if (previous) {
            SetThreadDpiAwarenessContext(previous);
        }
    }
};

using UiSettings2 = ABI::Windows::UI::ViewManagement::IUISettings2;

ComPtr<UiSettings2> open_text_scale() {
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

std::optional<double> read_text_scale(UiSettings2& settings) {
    double factor = 0;
    return SUCCEEDED(settings.get_TextScaleFactor(&factor)) && factor >= 1.0 && factor <= 2.25
        ? std::optional<double>(factor) : std::nullopt;
}

struct LiveControls {
    ComPtr<IUIAutomationRangeValuePattern> range;
    ComPtr<IUIAutomationInvokePattern> apply;
    double value = 0;
    double minimum = 0;
    double maximum = 0;
    BOOL apply_enabled = FALSE;
};

bool current_settings_control(IUIAutomationElement& element, DWORD pid, bool require_visible) {
    int provider = 0;
    BOOL offscreen = TRUE;
    return SUCCEEDED(element.get_CurrentProcessId(&provider)) && static_cast<DWORD>(provider) == pid
        && (!require_visible || (SUCCEEDED(element.get_CurrentIsOffscreen(&offscreen)) && !offscreen));
}

struct OriginalSettingsWindow {
    HWND window;
    DWORD thread;
};

struct SuccessorSettingsWindow {
    OriginalSettingsWindow original;
    OriginalSettingsWindow replacement;
};

bool original_settings_window_verified(const PackagedSettingsOwner& owner,
        const OriginalSettingsWindow& original) {
    if (!owner.verified()) {
        return false;
    }
    const auto visible = visible_windows(owner.pid, true);
    return visible.enumerated && visible.count == 1 && visible.window == original.window
        && visible.thread == original.thread
        && GetAncestor(original.window, GA_ROOT) == original.window
        && exact_visible_window(owner.process, owner.pid, original.window, original.thread);
}

std::optional<SuccessorSettingsWindow> sample_settings_successor(const PackagedSettingsOwner& owner,
        const WindowSnapshot& preexisting, const OriginalSettingsWindow& original) {
    if (!preexisting.complete || !owner.verified()) {
        return std::nullopt;
    }
    const auto visible = visible_windows(owner.pid, true);
    if (!visible.enumerated || visible.count != 1 || visible.window == original.window
        || preexisting.contains(visible.window)
        || GetAncestor(visible.window, GA_ROOT) != visible.window
        || !exact_visible_window(owner.process, owner.pid, visible.window, visible.thread)
        || !exact_window(owner.process, owner.pid, original.window, original.thread)
        || GetAncestor(original.window, GA_ROOT) != visible.window) {
        return std::nullopt;
    }
    return SuccessorSettingsWindow{original, {visible.window, visible.thread}};
}

bool same_settings_successor(const SuccessorSettingsWindow& expected,
        const std::optional<SuccessorSettingsWindow>& candidate) {
    return candidate && candidate->replacement.window == expected.replacement.window
        && candidate->replacement.thread == expected.replacement.thread;
}

std::optional<SuccessorSettingsWindow> pin_settings_successor(const PackagedSettingsOwner& owner,
        const WindowSnapshot& preexisting, const OriginalSettingsWindow& original) {
    auto first = sample_settings_successor(owner, preexisting, original);
    if (!first) {
        return std::nullopt;
    }
    Sleep(100);
    const auto second = sample_settings_successor(owner, preexisting, original);
    return same_settings_successor(*first, second) ? first : std::nullopt;
}

OriginalWindowState classify_original_window(const PackagedSettingsOwner& owner,
        const OriginalSettingsWindow& original) {
    DWORD pid = 0;
    const auto thread = GetWindowThreadProcessId(original.window, &pid);
    if (!thread) {
        return OriginalWindowState::missing;
    }
    if (pid != owner.pid) {
        return OriginalWindowState::owner_changed;
    }
    if (thread != original.thread) {
        return OriginalWindowState::thread_changed;
    }
    if (GetAncestor(original.window, GA_ROOT) != original.window) {
        return OriginalWindowState::not_top_level;
    }
    if (!IsWindowVisible(original.window)) {
        return OriginalWindowState::hidden;
    }
    return IsIconic(original.window) ? OriginalWindowState::minimized : OriginalWindowState::visible;
}

DirectWindowObservation observe_unavailable_original_window(const PackagedSettingsOwner& owner,
        const OriginalSettingsWindow& original) {
    struct Sample {
        OriginalWindowObservation observation;
        HWND alternate = nullptr;
        DWORD alternate_thread = 0;
        bool alternate_is_original_root = false;
    };
    const auto observe = [&]() -> Sample {
        if (!owner.verified()) {
            return {{OriginalWindowState::process_unverified, std::nullopt}};
        }
        const auto visible = visible_windows(owner.pid, true);
        if (!visible.enumerated) {
            return {{OriginalWindowState::enumeration_unavailable, std::nullopt}};
        }
        const auto state = classify_original_window(owner, original);
        const bool sole = visible.count == 1;
        Sample sample{{state, std::min(visible.count, 2u),
            sole && visible.window == original.window && visible.thread == original.thread
                && state == OriginalWindowState::visible}};
        if (sole && visible.window != original.window
            && exact_visible_window(owner.process, owner.pid, visible.window, visible.thread)) {
            sample.alternate = visible.window;
            sample.alternate_thread = visible.thread;
            sample.alternate_is_original_root = state == OriginalWindowState::not_top_level
                && GetAncestor(original.window, GA_ROOT) == visible.window;
        }
        return sample;
    };
    const auto first = observe();
    Sleep(100);
    const auto second = observe();
    const bool stable = first.alternate && first.alternate == second.alternate
        && first.alternate_thread == second.alternate_thread;
    return {first.observation, second.observation, stable,
        stable && first.alternate_is_original_root && second.alternate_is_original_root};
}

using LiveSettingsWindow = std::variant<OriginalSettingsWindow, SuccessorSettingsWindow, HostedSettingsFrame>;

struct LiveSettingsWindowSample {
    std::optional<LiveSettingsWindow> window;
    const char* reason = nullptr;
};

struct LiveSettingsRoute {
    const PackagedSettingsOwner& owner;
    const WindowSnapshot& preexisting;
    const std::optional<OriginalSettingsWindow> original;
    std::optional<SuccessorSettingsWindow> successor = std::nullopt;

    LiveSettingsWindowSample pin(Clock::time_point deadline) const {
        if (!original) {
            auto sample = wait_for_hosted_frame(owner, preexisting, deadline);
            if (sample.frame) {
                return {LiveSettingsWindow(std::move(*sample.frame))};
            }
            return {std::nullopt, sample.reason};
        }
        bool verified_once = false;
        while (Clock::now() < deadline) {
            const bool verified = successor
                ? same_settings_successor(*successor, sample_settings_successor(owner, preexisting, successor->original))
                : original_settings_window_verified(owner, *original);
            if (verified && verified_once) {
                return {successor ? LiveSettingsWindow(*successor) : LiveSettingsWindow(*original)};
            }
            verified_once = verified;
            Sleep(100);
        }
        return {std::nullopt, successor ? "directSettingsSuccessorUnavailable" : "directSettingsOriginalUnavailable"};
    }
};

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

bool settled_text_size(const LiveSettingsScope& scope, UiSettings2& winrt, double percent) {
    const auto controls = scope.controls();
    return controls && controls->value == percent && !controls->apply_enabled
        && read_text_scale(winrt) == percent / 100;
}

bool select_text_size(const LiveSettingsScope& scope, double percent,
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

bool apply_text_size(const LiveSettingsScope& scope, UiSettings2& winrt, double percent,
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

bool same_panel_extent(const PanelGeometry& first, const PanelGeometry& next) {
    return first.monitor == next.monitor && first.dpi == next.dpi && first.width == next.width;
}

bool expected_compact_size(const PanelGeometry& value, double factor) {
    // Freely's compact layout uses a 108-DIP baseline and scales only client height.
    return value.height == std::lround(108.0 * factor * value.dpi / 96.0);
}

std::optional<ScaleSample> wait_for_compact_scale(const CompactPanelPin& panel,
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

std::optional<LiveSettingsWindow> wait_for_settled_scale(const LiveSettingsRoute& route,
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

std::optional<LiveSettingsWindow> restore_text_size(const LiveSettingsRoute& route,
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

int observe_installed_text_scale(const LiveScaleRequest& request, const CompactPanelPin& panel,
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

} // namespace

int wmain(int argc, wchar_t** argv) {
    LaunchChecks checks;
    const bool live = argc == 7 && std::wstring_view(argv[1]) == L"--packaged-live-scale";
    const bool packaged = live || (argc == 2 && std::wstring_view(argv[1]) == L"--packaged-launch");
    if (argc != 1 && !packaged) {
        return report(checks, "noOp", "unsupportedLaunchOption");
    }
    const auto request = live ? parse_live_scale_request(argv) : std::nullopt;
    if (live && (!request || !environment_equals(L"FREELY_HOSTED_TEXT_SIZE_LIVE", L"1")
        || !environment_equals(L"GITHUB_ACTIONS", L"true")
        || !environment_equals(L"GITHUB_EVENT_NAME", L"workflow_dispatch")
        || !environment_equals(L"RUNNER_ENVIRONMENT", L"github-hosted")
        || !native_arm64(GetCurrentProcess()))) {
        return report(checks, "failed", "liveScaleRequiresDisposableArm64Runner");
    }
    const auto no_op = [&](const char* reason) {
        if (!request) {
            return report(checks, "noOp", reason);
        }
        LiveScaleEvidence evidence;
        evidence.reason = reason;
        return finish_live_scale(*request, evidence);
    };
    std::wstring identity;
    if (packaged) {
        if (!environment_equals(L"GITHUB_ACTIONS", L"true")
            || !environment_equals(L"RUNNER_ENVIRONMENT", L"github-hosted")) {
            return no_op("packagedLaunchRequiresHostedRunner");
        }
        identity = read_packaged_identity();
        if (identity.empty()) {
            return no_op("packageIdentityUnavailable");
        }
    }
    DWORD session = 0;
    if (!ProcessIdToSessionId(GetCurrentProcessId(), &session) || !session || !input_desktop_available()) {
        return no_op("interactiveDesktopUnavailable");
    }
    const auto panel = request ? pin_compact_panel(*request, session) : std::nullopt;
    if (request && !panel) {
        return no_op("installedCompactPanelUnverified");
    }
    const auto preexisting = preexisting_settings(session);
    if (!preexisting || *preexisting) {
        return no_op(preexisting ? "settingsAlreadyRunning" : "processSnapshotUnavailable");
    }
    // Exclude every preexisting HWND, including hidden frames that may be reused.
    const auto prelaunch_windows = packaged ? top_level_windows() : WindowSnapshot{};
    if (FAILED(CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED))) {
        return no_op("shellApartmentUnavailable");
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
        return no_op("packagedActivationUnavailable");
    }
    if (!launched || !process || !is_new_system_settings(process.get(), session, launched_at, checks)) {
        return no_op(launched ? "settingsOwnershipUnverified" : "settingsLaunchUnavailable");
    }

    const auto pid = GetProcessId(process.get());
    const PackagedSettingsOwner packaged_owner{process.get(), pid, session, launched_at, identity};
    HWND window = nullptr;
    DWORD window_thread = 0;
    if (packaged) {
        checks.application_identity_matches = matches_application_identity(process.get(), identity);
        if (!*checks.application_identity_matches) {
            return no_op("packagedIdentityUnverified");
        }
        window = wait_for_settings_window(process.get(), pid);
        if (!window) {
            return no_op("exactSettingsWindowUnavailable");
        }
        DWORD window_pid = 0;
        window_thread = GetWindowThreadProcessId(window, &window_pid);
        if (!window_thread || window_pid != pid) {
            return no_op("exactSettingsWindowUnavailable");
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
                auto discovered = discover_controls(window, pid, pid);
                if (discovered) {
                    controls = std::move(discovered->evidence);
                    break;
                }
            }
        }
        Sleep(100);
    }
    if (automation_ready) {
        CoUninitialize();
    }
    if (request && panel && navigated && window == original_window
        && (!navigation_issue || std::string_view(navigation_issue) == "postNavigationOriginalWindowStillVisible")) {
        // A URI may keep using the original Settings HWND. Never adopt the
        // different HWND observed during an unsuccessful re-pin.
        const LiveSettingsRoute route{packaged_owner, prelaunch_windows,
            OriginalSettingsWindow{original_window, original_thread}};
        return observe_installed_text_scale(*request, *panel, route);
    }
    if (navigation_issue) {
        if (packaged && navigated && std::string_view(navigation_issue) == "postNavigationWindowUnavailable") {
            if (request && panel) {
                const LiveSettingsRoute route{packaged_owner, prelaunch_windows, std::nullopt};
                return observe_installed_text_scale(*request, *panel, route);
            }
            return observe_hosted_frame(checks, packaged_owner, prelaunch_windows);
        }
        return no_op(navigation_issue);
    }
    if (request) {
        return no_op(navigated ? "liveScaleRequiresVerifiedSettingsWindow" : "settingsNavigationUnavailable");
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
