#pragma once

// Navigation can keep the original Settings window, replace it, or present
// it in an ApplicationFrameHost window. Recheck ownership on every sample.
#include "SettingsWindow.h"

#include <algorithm>
#include <array>
#include <chrono>
#include <iterator>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <variant>

namespace freely::text_size {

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

inline BOOL CALLBACK snapshot_window(HWND window, LPARAM context) {
    auto& snapshot = *reinterpret_cast<WindowSnapshot*>(context);
    if (snapshot.count == snapshot.windows.size()) {
        return FALSE;
    }
    snapshot.windows[snapshot.count++] = window;
    return TRUE;
}

inline WindowSnapshot top_level_windows() {
    WindowSnapshot snapshot;
    snapshot.complete = EnumWindows(snapshot_window, reinterpret_cast<LPARAM>(&snapshot)) != FALSE;
    return snapshot;
}

inline bool window_class_is(HWND window, std::wstring_view expected) {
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

inline BOOL CALLBACK collect_settings_child(HWND window, LPARAM context) {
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

inline bool is_system_frame_host(HANDLE process, DWORD session) {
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

inline HostedFrameSample sample_hosted_frame(const PackagedSettingsOwner& owner,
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

inline HostedFrameSample wait_for_hosted_frame(const PackagedSettingsOwner& owner,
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

struct OriginalSettingsWindow {
    HWND window;
    DWORD thread;
};

struct SuccessorSettingsWindow {
    OriginalSettingsWindow original;
    OriginalSettingsWindow replacement;
};

inline bool original_settings_window_verified(const PackagedSettingsOwner& owner,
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

inline std::optional<SuccessorSettingsWindow> sample_settings_successor(const PackagedSettingsOwner& owner,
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

inline bool same_settings_successor(const SuccessorSettingsWindow& expected,
        const std::optional<SuccessorSettingsWindow>& candidate) {
    return candidate && candidate->replacement.window == expected.replacement.window
        && candidate->replacement.thread == expected.replacement.thread;
}

inline std::optional<SuccessorSettingsWindow> pin_settings_successor(const PackagedSettingsOwner& owner,
        const WindowSnapshot& preexisting, const OriginalSettingsWindow& original) {
    auto first = sample_settings_successor(owner, preexisting, original);
    if (!first) {
        return std::nullopt;
    }
    Sleep(100);
    const auto second = sample_settings_successor(owner, preexisting, original);
    return same_settings_successor(*first, second) ? first : std::nullopt;
}

inline OriginalWindowState classify_original_window(const PackagedSettingsOwner& owner,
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

inline DirectWindowObservation observe_unavailable_original_window(const PackagedSettingsOwner& owner,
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

} // namespace freely::text_size
