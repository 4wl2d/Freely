#include <Windows.h>
#include <objbase.h>
#include <UIAutomation.h>
#include <OleAuto.h>
#include <wrl/client.h>

#include <cerrno>
#include <chrono>
#include <climits>
#include <cstdio>
#include <cwchar>
#include <string_view>
#include <utility>

namespace {

using Microsoft::WRL::ComPtr;
using Clock = std::chrono::steady_clock;

unsigned long long decimal(const wchar_t* text) {
    for (const wchar_t* digit = text; *digit; ++digit) {
        if (*digit < L'0' || *digit > L'9') {
            return 0;
        }
    }
    errno = 0;
    const auto value = std::wcstoull(text, nullptr, 10);
    return errno == 0 ? value : 0;
}

bool matches_panel(HWND window, DWORD pid, HANDLE process) {
    DWORD owner = 0;
    return GetWindowThreadProcessId(window, &owner) != 0 && owner == pid
        && IsWindowVisible(window) && WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
}

bool panel_is_active(HWND window, DWORD pid) {
    DWORD owner = 0;
    const auto thread = GetWindowThreadProcessId(window, &owner);
    GUITHREADINFO gui{};
    gui.cbSize = static_cast<DWORD>(sizeof(gui));
    return thread != 0 && owner == pid && GetGUIThreadInfo(thread, &gui) && gui.hwndActive == window;
}

ComPtr<IUIAutomationInvokePattern> enabled_invoke(IUIAutomationElement* element) {
    BOOL enabled = FALSE;
    ComPtr<IUIAutomationInvokePattern> invoke;
    if (FAILED(element->get_CurrentIsEnabled(&enabled)) || !enabled
        || FAILED(element->GetCurrentPatternAs(UIA_InvokePatternId, IID_PPV_ARGS(invoke.GetAddressOf())))) {
        return {};
    }
    return invoke;
}

// A radio choice is selected, not invoked: UI Automation offers it SelectionItem only.
ComPtr<IUIAutomationSelectionItemPattern> enabled_selection(IUIAutomationElement* element) {
    BOOL enabled = FALSE;
    ComPtr<IUIAutomationSelectionItemPattern> selection;
    if (FAILED(element->get_CurrentIsEnabled(&enabled)) || !enabled
        || FAILED(element->GetCurrentPatternAs(UIA_SelectionItemPatternId,
            IID_PPV_ARGS(selection.GetAddressOf()))) || !selection) {
        return {};
    }
    return selection;
}

enum class Language { English, Russian };

bool matches_disclosure(std::wstring_view label, Language language) {
    if (language == Language::Russian) {
        return label.find(L"Добро пожаловать в Freely.") == 0
            && label.find(L"Обе стороны разговора сразу в тексте.") != std::wstring_view::npos
            && label.find(L"Звук остаётся на этом компьютере, если вы сами не решите иначе.")
                != std::wstring_view::npos
            && label.find(L"Шаг 1 / 5") != std::wstring_view::npos;
    }
    return label.find(L"Welcome to Freely.") == 0
        && label.find(L"Both sides of your call, written down as you talk.") != std::wstring_view::npos
        && label.find(L"Your audio stays on this PC unless you say otherwise.")
            != std::wstring_view::npos
        && label.find(L"Step 1 / 5") != std::wstring_view::npos;
}

struct WelcomeInspection {
    // The provider choice belongs to the later answers step.
    int missing = 15;
    ComPtr<IUIAutomationInvokePattern> language_switch;
};

WelcomeInspection inspect_welcome(IUIAutomation2* automation, IUIAutomationCondition* condition,
    HWND window, DWORD pid, Language language) {
    ComPtr<IUIAutomationElement> root;
    ComPtr<IUIAutomationElementArray> elements;
    int owner = 0;
    int length = 0;
    if (FAILED(automation->ElementFromHandle(window, root.GetAddressOf())) || !root
        || FAILED(root->get_CurrentProcessId(&owner)) || static_cast<DWORD>(owner) != pid
        || FAILED(root->FindAll(TreeScope_Descendants, condition, elements.GetAddressOf())) || !elements
        || FAILED(elements->get_Length(&length)) || length < 0 || length > 128) {
        return {};
    }

    int introductions = 0;
    int audio_buttons = 0;
    int connect_buttons = 0;
    int language_buttons = 0;
    WelcomeInspection inspection;
    const bool russian = language == Language::Russian;
    const std::wstring_view audio = russian ? L"Настроить звук" : L"Set up audio";
    const std::wstring_view connect = russian ? L"Подключить ИИ" : L"Connect AI";
    const std::wstring_view switch_label = russian ? L"English" : L"Русский";
    for (int index = 0; index < length; ++index) {
        ComPtr<IUIAutomationElement> element;
        CONTROLTYPEID type = 0;
        if (FAILED(elements->GetElement(index, element.GetAddressOf())) || !element
            || FAILED(element->get_CurrentControlType(&type))
            || (type != UIA_TextControlTypeId && type != UIA_ButtonControlTypeId)) {
            continue;
        }
        BSTR name = nullptr;
        const auto result = element->get_CurrentName(&name);
        if (SUCCEEDED(result) && name) {
            const std::wstring_view label(name, SysStringLen(name));
            if (type == UIA_TextControlTypeId && matches_disclosure(label, language)) {
                ++introductions;
            } else if (type == UIA_ButtonControlTypeId) {
                if (label == audio && enabled_invoke(element.Get())) {
                    ++audio_buttons;
                } else if (label == connect) {
                    ++connect_buttons;
                } else if (label == switch_label) {
                    int button_owner = 0;
                    if (SUCCEEDED(element->get_CurrentProcessId(&button_owner))
                        && static_cast<DWORD>(button_owner) == pid) {
                        if (auto invoke = enabled_invoke(element.Get())) {
                            ++language_buttons;
                            inspection.language_switch = std::move(invoke);
                        }
                    }
                }
            }
        }
        SysFreeString(name);
    }
    inspection.missing = (introductions == 1 ? 0 : 1) | (audio_buttons == 1 ? 0 : 2)
        | (connect_buttons == 0 ? 0 : 4) | (language_buttons == 1 ? 0 : 8);
    return inspection;
}

int confirm_russian(IUIAutomation2* automation, IUIAutomationCondition* condition,
    HWND window, DWORD pid, HANDLE process) {
    const auto deadline = Clock::now() + std::chrono::seconds(5);
    int missing = 15;
    do {
        if (!matches_panel(window, pid, process)) {
            return 3;
        }
        missing = inspect_welcome(automation, condition, window, pid, Language::Russian).missing;
        if (missing == 0) {
            return matches_panel(window, pid, process) ? 0 : 3;
        }
        Sleep(75);
    } while (Clock::now() < deadline);
    return 30 + missing;
}

ComPtr<IUIAutomation2> connect_automation() {
    ComPtr<IUIAutomation2> automation;
    if (FAILED(CoCreateInstance(__uuidof(CUIAutomation8), nullptr, CLSCTX_INPROC_SERVER,
            IID_PPV_ARGS(automation.GetAddressOf()))) || !automation
        || FAILED(automation->put_ConnectionTimeout(1000))
        || FAILED(automation->put_TransactionTimeout(1000))
        || FAILED(automation->put_AutoSetFocus(FALSE))) {
        return {};
    }
    return automation;
}

int read_welcome(HWND window, DWORD pid, HANDLE process) {
    auto automation = connect_automation();
    ComPtr<IUIAutomationCondition> condition;
    if (!automation
        || FAILED(automation->CreateTrueCondition(condition.GetAddressOf())) || !condition) {
        return 4;
    }

    const auto deadline = Clock::now() + std::chrono::seconds(5);
    int missing = 15;
    do {
        if (!matches_panel(window, pid, process)) {
            return 3;
        }
        auto english = inspect_welcome(automation.Get(), condition.Get(), window, pid, Language::English);
        missing = english.missing;
        if (missing == 0 && panel_is_active(window, pid)) {
            if (!matches_panel(window, pid, process)) {
                return 3;
            }
            // Invoke only the ephemeral language toggle and require an observed new tree.
            if (FAILED(english.language_switch->Invoke())) {
                return 6;
            }
            return confirm_russian(automation.Get(), condition.Get(), window, pid, process);
        }
        Sleep(75);
    } while (Clock::now() < deadline);
    return missing == 0 ? 5 : 10 + missing;
}

struct ActionTarget {
    const wchar_t* name;
    CONTROLTYPEID type;
    bool invoke;
    int wheel_notches = 0;
    unsigned max_scrolls = 1;
    const wchar_t* warning_name = nullptr;
};

ActionTarget action_target(std::wstring_view action) {
    if (action == L"commit-welcome") {
        return {L"Set up audio", UIA_ButtonControlTypeId, true, -1, 12};
    }
    if (action == L"guide-audio") {
        return {L"Set up transcription", UIA_ButtonControlTypeId, true, -1, 12};
    }
    if (action == L"guide-speech") {
        return {L"Continue", UIA_ButtonControlTypeId, true, -1, 12};
    }
    if (action == L"observe-optional-ai") {
        return {L"Connect AI", UIA_ButtonControlTypeId, false, -1, 12};
    }
    if (action == L"guide-transcription") {
        return {L"Not now", UIA_ButtonControlTypeId, true, -1, 12};
    }
    if (action == L"observe-ready") {
        return {L"Start meeting", UIA_ButtonControlTypeId, false, -1, 12};
    }
    if (action == L"start-meeting") {
        return {L"Start meeting", UIA_ButtonControlTypeId, true, -32};
    }
    if (action == L"confirm-speech") {
        return {L"Agree and start meeting", UIA_ButtonControlTypeId, true, -32};
    }
    // The End dialog keeps the transcript by default when there is one, and
    // Save and end opens a file dialog. Choose Don't save first, so the
    // primary ends the meeting without a file. It names what is lost only
    // when something was transcribed.
    if (action == L"choose-end-without-saving") {
        return {L"Don't save", UIA_RadioButtonControlTypeId, true};
    }
    if (action == L"confirm-end") {
        return {L"End meeting", UIA_ButtonControlTypeId, true, 0, 1, L"End without saving"};
    }
    if (action == L"observe-recovering") {
        return {L"Cloud transcription · Audio stopped", UIA_StatusBarControlTypeId, false};
    }
    if (action == L"enable-privacy") {
        return {L"Privacy off", UIA_ButtonControlTypeId, true};
    }
    if (action == L"observe-privacy-on" || action == L"disable-privacy") {
        return {L"Privacy on", UIA_ButtonControlTypeId, action == L"disable-privacy", 0, 1,
            L"Privacy on · Check capture"};
    }
    if (action == L"observe-privacy-off") {
        return {L"Privacy off", UIA_ButtonControlTypeId, false, 0, 1, L"Privacy off · Check capture"};
    }
    if (action == L"stop-cloud-audio") {
        return {L"Stop sending audio…", UIA_ButtonControlTypeId, true};
    }
    // Stop sending audio… asks first; this confirms the question.
    if (action == L"confirm-stop-cloud-audio") {
        return {L"Stop sending audio", UIA_ButtonControlTypeId, true};
    }
    if (action == L"observe-cloud-audio-stopped") {
        return {L"Cloud audio stopped · Paused", UIA_StatusBarControlTypeId, false};
    }
    if (action == L"expand-meeting") {
        return {L"Expand", UIA_ButtonControlTypeId, true};
    }
    if (action == L"observe-expanded-meeting") {
        return {L"Collapse", UIA_ButtonControlTypeId, false};
    }
    if (action == L"meeting-preferences") {
        return {L"Meeting preferences", UIA_ButtonControlTypeId, true, -1, 16};
    }
    if (action == L"choose-russian-next-meeting") {
        return {L"Answer in Russian next meeting", UIA_ButtonControlTypeId, true, -1, 16};
    }
    if (action == L"observe-russian-next-meeting") {
        return {L"Answer language for the next meeting · Russian", UIA_StatusBarControlTypeId, false, 1, 16};
    }
    return {};
}

ComPtr<IUIAutomationCondition> exact_target_condition(IUIAutomation2* automation, ActionTarget target) {
    VARIANT name{};
    name.vt = VT_BSTR;
    name.bstrVal = SysAllocString(target.name);
    if (!name.bstrVal) {
        return {};
    }
    ComPtr<IUIAutomationCondition> name_condition;
    const auto name_result = automation->CreatePropertyCondition(
        UIA_NamePropertyId, name, name_condition.GetAddressOf());
    SysFreeString(name.bstrVal);

    VARIANT type{};
    type.vt = VT_I4;
    type.lVal = target.type;
    ComPtr<IUIAutomationCondition> type_condition;
    ComPtr<IUIAutomationCondition> condition;
    if (FAILED(name_result) || !name_condition
        || FAILED(automation->CreatePropertyCondition(UIA_ControlTypePropertyId, type,
            type_condition.GetAddressOf())) || !type_condition
        || FAILED(automation->CreateAndCondition(name_condition.Get(), type_condition.Get(),
            condition.GetAddressOf()))) {
        return {};
    }
    return condition;
}

bool scroll_exact_panel(HWND window, DWORD pid, HANDLE process, int wheel_notches) {
    const auto previous_dpi = SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(window));
    if (!previous_dpi) {
        return false;
    }
    RECT client{};
    const bool has_client = GetClientRect(window, &client)
        && client.right > client.left && client.bottom > client.top;
    POINT centre{client.left + (client.right - client.left) / 2,
        client.top + (client.bottom - client.top) / 2};
    const bool has_screen_point = has_client && ClientToScreen(window, &centre);
    if (!SetThreadDpiAwarenessContext(previous_dpi) || !has_screen_point
        || centre.x < SHRT_MIN || centre.x > SHRT_MAX || centre.y < SHRT_MIN || centre.y > SHRT_MAX
        || !matches_panel(window, pid, process) || IsIconic(window) || !panel_is_active(window, pid)) {
        return false;
    }
    // Scroll this HWND without moving the system pointer.
    const auto scroll_delta = static_cast<WORD>(wheel_notches * WHEEL_DELTA);
    return PostMessageW(window, WM_MOUSEWHEEL, MAKEWPARAM(0, scroll_delta),
        MAKELPARAM(static_cast<WORD>(centre.x), static_cast<WORD>(centre.y))) != FALSE;
}

int probe_action(HWND window, DWORD pid, HANDLE process, ActionTarget target) {
    const auto active_panel = [&] {
        return matches_panel(window, pid, process) && !IsIconic(window)
            && panel_is_active(window, pid);
    };
    auto automation = connect_automation();
    auto condition = automation
        ? exact_target_condition(automation.Get(), target)
        : ComPtr<IUIAutomationCondition>{};
    auto warning = condition && target.warning_name
        ? exact_target_condition(automation.Get(), {target.warning_name, target.type, target.invoke})
        : ComPtr<IUIAutomationCondition>{};
    if (!condition || (target.warning_name && !warning)) {
        return 4;
    }

    const auto deadline = Clock::now() + std::chrono::seconds(5);
    auto next_scroll = Clock::now();
    bool active_seen = false;
    bool target_seen = false;
    unsigned scrolls = 0;
    do {
        if (!matches_panel(window, pid, process)) {
            return 3;
        }
        if (!active_panel()) {
            Sleep(75);
            continue;
        }
        active_seen = true;
        ComPtr<IUIAutomationElement> root;
        ComPtr<IUIAutomationElementArray> matches;
        int owner = 0;
        int count = 0;
        if (SUCCEEDED(automation->ElementFromHandle(window, root.GetAddressOf())) && root
            && SUCCEEDED(root->get_CurrentProcessId(&owner))) {
            if (static_cast<DWORD>(owner) != pid) {
                return 3;
            }
            if (SUCCEEDED(root->FindAll(TreeScope_Descendants, condition.Get(), matches.GetAddressOf()))
                && matches && SUCCEEDED(matches->get_Length(&count))) {
                const bool limited = count == 0 && warning;
                if (limited && (FAILED(root->FindAll(TreeScope_Descendants, warning.Get(),
                        matches.ReleaseAndGetAddressOf())) || !matches || FAILED(matches->get_Length(&count)))) {
                    continue;
                }
                if (count > 1) {
                    return 6;
                }
                if (count == 0 && target.wheel_notches != 0 && scrolls < target.max_scrolls
                    && Clock::now() >= next_scroll) {
                    if (!active_panel()) {
                        return 3;
                    }
                    if (!scroll_exact_panel(window, pid, process, target.wheel_notches)) {
                        return 9;
                    }
                    ++scrolls;
                    next_scroll = Clock::now() + std::chrono::milliseconds(150);
                }
                target_seen = target_seen || count == 1;
                ComPtr<IUIAutomationElement> element;
                if (count == 1 && SUCCEEDED(matches->GetElement(0, element.GetAddressOf())) && element
                    && SUCCEEDED(element->get_CurrentProcessId(&owner))) {
                    if (static_cast<DWORD>(owner) != pid || !active_panel()) {
                        return 3;
                    }
                    if (Clock::now() >= deadline) {
                        return 10;
                    }
                    if (!target.invoke) {
                        if (target.type == UIA_ButtonControlTypeId && !enabled_invoke(element.Get())) {
                            return 11;
                        }
                        // Only a matching, actionable privacy warning may report limited support.
                        return limited ? 12 : 0;
                    }
                    if (target.type == UIA_RadioButtonControlTypeId) {
                        if (auto selection = enabled_selection(element.Get())) {
                            if (!active_panel()) {
                                return 3;
                            }
                            if (Clock::now() >= deadline) {
                                return 10;
                            }
                            // Selecting the chosen row again is a successful no-op.
                            return SUCCEEDED(selection->Select()) ? 0 : 7;
                        }
                    } else if (auto invoke = enabled_invoke(element.Get())) {
                        if (!active_panel()) {
                            return 3;
                        }
                        if (Clock::now() >= deadline) {
                            return 10;
                        }
                        // The request may have reached the panel even on failure.
                        return SUCCEEDED(invoke->Invoke()) ? 0 : 7;
                    }
                }
            }
        }
        Sleep(75);
    } while (Clock::now() < deadline);
    RECT client{};
    if (matches_panel(window, pid, process) && GetClientRect(window, &client)) {
        std::fprintf(stderr, "UIA target wait: client=%ldx%ld active_seen=%d target_seen=%d scrolls=%u\n",
            client.right - client.left, client.bottom - client.top, active_seen, target_seen, scrolls);
    }
    if (!active_seen) {
        return 8;
    }
    return target_seen ? 10 : 5;
}

}  // namespace

int wmain(int argc, wchar_t** argv) {
    if (argc != 3 && argc != 4) {
        return 2;
    }
    const auto target = argc == 4 ? action_target(argv[3]) : ActionTarget{};
    if (argc == 4 && !target.name) {
        return 2;
    }
    const auto window_arg = decimal(argv[1]);
    const auto pid_arg = decimal(argv[2]);
    const auto window_value = static_cast<UINT_PTR>(window_arg);
    if (window_value == 0 || window_value != window_arg || pid_arg == 0 || pid_arg > MAXDWORD) {
        return 2;
    }
    const auto window = reinterpret_cast<HWND>(window_value);
    const auto pid = static_cast<DWORD>(pid_arg);
    HANDLE process = OpenProcess(SYNCHRONIZE, FALSE, pid);
    if (!process) {
        return 3;
    }
    int result = 3;
    if (matches_panel(window, pid, process)) {
        if (SUCCEEDED(CoInitializeEx(nullptr, COINIT_MULTITHREADED))) {
            result = target.name
                ? probe_action(window, pid, process, target)
                : read_welcome(window, pid, process);
            CoUninitialize();
        } else {
            result = 4;
        }
    }
    CloseHandle(process);
    return result;
}
