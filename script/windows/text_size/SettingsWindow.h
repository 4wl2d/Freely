#pragma once

// Bind the Settings process and top-level HWND to this probe's launch and
// desktop session. A window title alone cannot establish ownership.
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <appmodel.h>
#include <shellapi.h>
#include <shobjidl.h>
#include <tlhelp32.h>
#include <wrl/client.h>

#include <chrono>
#include <cstdio>
#include <iterator>
#include <memory>
#include <optional>
#include <string>
#include <string_view>

namespace freely::text_size {

using Microsoft::WRL::ComPtr;
using Handle = std::unique_ptr<void, decltype(&CloseHandle)>;
using Clock = std::chrono::steady_clock;
inline constexpr wchar_t settings_uri[] = L"ms-settings:easeofaccess-display";
inline constexpr DWORD identity_capacity = 130;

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

inline bool input_desktop_available() {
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

inline std::optional<bool> preexisting_settings(DWORD session) {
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

inline bool is_new_system_settings(HANDLE process, DWORD session, FILETIME launched_at, LaunchChecks& checks) {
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

inline std::wstring read_packaged_identity() {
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

inline Handle launch_packaged_settings(const std::wstring& identity, LaunchChecks& checks) {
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

inline bool matches_application_identity(HANDLE process, const std::wstring& identity) {
    wchar_t actual[identity_capacity]{};
    UINT32 length = identity_capacity;
    return GetApplicationUserModelId(process, &length, actual) == ERROR_SUCCESS && identity == actual;
}

inline SHELLEXECUTEINFOW settings_uri_request(ULONG mask) {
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

inline BOOL CALLBACK collect_window(HWND window, LPARAM context) {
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

inline VisibleWindows visible_windows(DWORD pid, bool include_iconic = false) {
    VisibleWindows found{pid};
    found.include_iconic = include_iconic;
    found.enumerated = EnumWindows(collect_window, reinterpret_cast<LPARAM>(&found)) != FALSE;
    if (!found.enumerated) {
        found.count = 0;
    }
    return found;
}

inline bool exact_window(HANDLE process, DWORD pid, HWND window, DWORD expected_thread = 0) {
    if (WaitForSingleObject(process, 0) != WAIT_TIMEOUT) {
        return false;
    }
    DWORD owner = 0;
    const DWORD thread = GetWindowThreadProcessId(window, &owner);
    return thread && owner == pid && (!expected_thread || thread == expected_thread);
}

inline bool exact_visible_window(HANDLE process, DWORD pid, HWND window, DWORD expected_thread = 0) {
    return exact_window(process, pid, window, expected_thread) && IsWindowVisible(window) && !IsIconic(window);
}

inline HWND wait_for_settings_window(HANDLE process, DWORD pid) {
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

inline const char* replacement_blocker(HWND original, DWORD original_thread, DWORD pid) {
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

inline NavigationWindow wait_for_navigated_window(const PackagedSettingsOwner& owner,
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

inline bool packaged_close_confirmed(const PackagedSettingsOwner& owner, HWND window) {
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

} // namespace freely::text_size
