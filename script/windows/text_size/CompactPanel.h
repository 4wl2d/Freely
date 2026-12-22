#pragma once

// Keep each measurement bound to the original Freely process and panel.
#include "SettingsWindow.h"

#include <cerrno>
#include <cmath>
#include <cstdint>
#include <cwchar>
#include <optional>
#include <string>
#include <string_view>
#include <utility>

namespace freely::text_size {

struct LiveScaleRequest {
    HWND window;
    DWORD pid;
    ULONGLONG created;
    std::wstring image;
    std::wstring receipt;
};

inline std::optional<ULONGLONG> decimal_argument(const wchar_t* value) {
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

inline std::optional<LiveScaleRequest> parse_live_scale_request(wchar_t** argv) {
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

inline bool native_arm64(HANDLE process) {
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

inline std::optional<CompactPanelPin> pin_compact_panel(const LiveScaleRequest& request, DWORD session) {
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

inline bool same_panel_extent(const PanelGeometry& first, const PanelGeometry& next) {
    return first.monitor == next.monitor && first.dpi == next.dpi;
}

inline bool expected_compact_size(const PanelGeometry& value, double factor) {
    // Freely's compact layout is 480 by 108 DIP at 100% and grows with the text on both sides.
    return value.width == std::lround(480.0 * factor * value.dpi / 96.0) && value.height == std::lround(108.0 * factor * value.dpi / 96.0);
}

} // namespace freely::text_size
