// Both hosted jobs compile this probe as one C++17 translation unit.
// Discovery only reads Settings. The opt-in live path owns restoration.
#include "text_size/CompactPanel.h"
#include "text_size/Controls.h"
#include "text_size/Evidence.h"
#include "text_size/LiveScale.h"
#include "text_size/SettingsRoute.h"
#include "text_size/SettingsWindow.h"

#include <chrono>
#include <iterator>
#include <optional>
#include <string>
#include <string_view>
#include <utility>

namespace freely::text_size {

// The shell uses an STA and UI Automation uses an MTA on the same thread.
// Leave each apartment before entering a different one.
struct ComApartment {
    explicit ComApartment(DWORD mode) : ready(SUCCEEDED(CoInitializeEx(nullptr, mode))) {}
    ComApartment(const ComApartment&) = delete;
    ComApartment& operator=(const ComApartment&) = delete;
    ~ComApartment() {
        if (ready) CoUninitialize();
    }
    const bool ready;
};

bool environment_equals(const wchar_t* name, std::wstring_view expected) {
    wchar_t value[32]{};
    const auto length = GetEnvironmentVariableW(name, value, static_cast<DWORD>(std::size(value)));
    return length == expected.size() && std::wstring_view(value, length) == expected;
}

int observe_hosted_frame(LaunchChecks& checks, const PackagedSettingsOwner& owner,
        const WindowSnapshot& preexisting) {
    checks.hosted_frame_verified = false;
    const auto pinned = wait_for_hosted_frame(owner, preexisting, Clock::now() + std::chrono::seconds(2));
    if (!pinned.frame) {
        return report(checks, "noOp", pinned.reason);
    }
    const auto& frame = *pinned.frame;
    std::optional<std::string> evidence;
    {
        const ComApartment automation(COINIT_MULTITHREADED);
        if (!automation.ready) {
            return report(checks, "noOp", "hostedFrameAutomationUnavailable");
        }
        if (auto controls = discover_controls(frame.window, frame.pid, owner.pid, frame.child)) {
            evidence = describe_controls(*controls);
        }
    }
    const auto after = sample_hosted_frame(owner, preexisting);
    if (!after.frame || !frame.same_as(*after.frame)) {
        return report(checks, "noOp", after.reason ? after.reason : "hostedFrameChangedDuringRead");
    }
    checks.hosted_frame_verified = true;
    // Reclaiming the verified broker frame is the disposable VM's responsibility.
    return evidence ? report(checks, "observed", "none", "notAttempted", *evidence)
                    : report(checks, "noOp", "hostedFrameControlsUnavailableOrAmbiguous");
}

struct DirectDiscovery {
    NavigationWindow selected;
    std::optional<std::string> controls;
};

DirectDiscovery inspect_direct_window(LaunchChecks& checks, const PackagedSettingsOwner& owner,
        const std::optional<OriginalSettingsWindow>& original, bool navigated) {
    // A shell URI can start directly on the Text size page. Packaged activation
    // starts with a pinned Settings window and can change it once on navigation.
    const auto pid = owner.pid;
    auto [window, window_thread] = original.value_or(OriginalSettingsWindow{});
    std::optional<std::string> controls;
    const char* navigation_issue = nullptr;
    if (original && navigated) {
        checks.navigation_window_repinned = false;
    }
    const ComApartment automation(COINIT_MULTITHREADED);
    const auto deadline = Clock::now() + std::chrono::seconds(8);
    while (navigated && Clock::now() < deadline && WaitForSingleObject(owner.process, 0) == WAIT_TIMEOUT) {
        const auto found = visible_windows(pid);
        if (original) {
            if (!found.enumerated || found.count > 1) {
                navigation_issue = found.enumerated ? "postNavigationWindowsAmbiguous"
                                                    : "postNavigationEnumerationUnavailable";
                break;
            }
            if (found.count != 1 || found.window != window || found.thread != window_thread) {
                if (window != original->window) {
                    navigation_issue = "postNavigationRepinnedWindowChanged";
                    break;
                }
                const auto selected = wait_for_navigated_window(
                    owner, original->window, original->thread, deadline);
                if (!selected.window) {
                    navigation_issue = selected.reason;
                    break;
                }
                window = selected.window;
                window_thread = selected.thread;
                checks.navigation_window_repinned = window != original->window;
                continue;
            }
        } else if (found.count > 1 || (window && found.window && window != found.window)) {
            break;
        }
        if (found.count == 1) {
            window = found.window;
            if (automation.ready && exact_visible_window(owner.process, pid, window, window_thread)) {
                auto discovered = discover_controls(window, pid, pid);
                if (discovered) {
                    controls = describe_controls(*discovered);
                    break;
                }
            }
        }
        Sleep(100);
    }
    return {{window, window_thread, navigation_issue}, std::move(controls)};
}

int close_direct_window(const LaunchChecks& checks, const PackagedSettingsOwner& owner,
        const std::optional<OriginalSettingsWindow>& original, bool navigated,
        const DirectDiscovery& discovery) {
    const auto pid = owner.pid;
    const auto window = discovery.selected.window;
    const auto window_thread = discovery.selected.thread;
    const auto& controls = discovery.controls;
    if (original && !owner.verified()) {
        return report(checks, "noOp", navigated ? "postNavigationProcessUnverified" : "settingsOwnershipUnverified");
    }
    if (original && window != original->window) {
        if (const auto reason = replacement_blocker(original->window, original->thread, pid)) {
            return report(checks, "noOp", reason);
        }
    }
    const auto remaining = visible_windows(pid);
    if (!window || remaining.count != 1 || remaining.window != window
        || !exact_visible_window(owner.process, pid, window, window_thread)) {
        if (original && navigated) {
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
        return original ? packaged_close_confirmed(owner, window)
                        : !exact_window(owner.process, pid, window);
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

} // namespace freely::text_size

int wmain(int argc, wchar_t** argv) {
    using namespace freely::text_size;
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
    FILETIME launched_at{};
    Handle process(nullptr, CloseHandle);
    {
        const ComApartment shell(COINIT_APARTMENTTHREADED);
        if (!shell.ready) {
            return no_op("shellApartmentUnavailable");
        }
        GetSystemTimeAsFileTime(&launched_at);
        if (packaged) {
            process = launch_packaged_settings(identity, checks);
        } else {
            auto launch = settings_uri_request(SEE_MASK_NOCLOSEPROCESS);
            checks.shell_succeeded = ShellExecuteExW(&launch) != FALSE;
            process.reset(launch.hProcess);
        }
    }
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
    std::optional<OriginalSettingsWindow> original;
    if (packaged) {
        checks.application_identity_matches = matches_application_identity(process.get(), identity);
        if (!*checks.application_identity_matches) {
            return no_op("packagedIdentityUnverified");
        }
        const auto window = wait_for_settings_window(process.get(), pid);
        if (!window) {
            return no_op("exactSettingsWindowUnavailable");
        }
        DWORD window_pid = 0;
        const auto window_thread = GetWindowThreadProcessId(window, &window_pid);
        if (!window_thread || window_pid != pid) {
            return no_op("exactSettingsWindowUnavailable");
        }
        original = OriginalSettingsWindow{window, window_thread};
        checks.uri_navigation_succeeded = false;
        const ComApartment shell(COINIT_APARTMENTTHREADED);
        if (shell.ready) {
            const auto found = visible_windows(pid);
            if (found.count == 1 && found.window == window && packaged_owner.verified()
                && exact_visible_window(process.get(), pid, window, window_thread)) {
                auto navigation = settings_uri_request(0);
                checks.uri_navigation_succeeded = ShellExecuteExW(&navigation) != FALSE;
            }
        }
    }
    const bool navigated = !packaged || *checks.uri_navigation_succeeded;
    const auto discovery = inspect_direct_window(checks, packaged_owner, original, navigated);
    const auto navigation_issue = discovery.selected.reason;
    if (request && panel && navigated && original && discovery.selected.window == original->window
        && (!navigation_issue || std::string_view(navigation_issue) == "postNavigationOriginalWindowStillVisible")) {
        // A URI may keep using the original Settings HWND. Never adopt the
        // different HWND observed during an unsuccessful re-pin.
        const LiveSettingsRoute route{packaged_owner, prelaunch_windows, original};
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
    return close_direct_window(checks, packaged_owner, original, navigated, discovery);
}
