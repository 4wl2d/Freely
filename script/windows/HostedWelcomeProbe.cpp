#include <Windows.h>
#include <objbase.h>
#include <UIAutomation.h>
#include <OleAuto.h>
#include <wrl/client.h>

#include <cerrno>
#include <chrono>
#include <cwchar>
#include <string_view>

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

bool can_invoke(IUIAutomationElement* element) {
    BOOL enabled = FALSE;
    ComPtr<IUIAutomationInvokePattern> invoke;
    return SUCCEEDED(element->get_CurrentIsEnabled(&enabled)) && enabled
        && SUCCEEDED(element->GetCurrentPatternAs(UIA_InvokePatternId, IID_PPV_ARGS(invoke.GetAddressOf())))
        && invoke;
}

// The three bits describe missing or ambiguous expected elements, without logging the tree.
int missing_elements(IUIAutomation2* automation, IUIAutomationCondition* condition, HWND window, DWORD pid) {
    ComPtr<IUIAutomationElement> root;
    ComPtr<IUIAutomationElementArray> elements;
    int owner = 0;
    int length = 0;
    if (FAILED(automation->ElementFromHandle(window, root.GetAddressOf())) || !root
        || FAILED(root->get_CurrentProcessId(&owner)) || static_cast<DWORD>(owner) != pid
        || FAILED(root->FindAll(TreeScope_Descendants, condition, elements.GetAddressOf())) || !elements
        || FAILED(elements->get_Length(&length)) || length < 0 || length > 128) {
        return 7;
    }

    int introductions = 0;
    int local_buttons = 0;
    int connect_buttons = 0;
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
            if (type == UIA_TextControlTypeId && label.find(L"Welcome to Freely.") == 0
                && label.find(L"Local transcription keeps audio on this PC.") != std::wstring_view::npos
                && label.find(L"Cloud transcription") != std::wstring_view::npos) {
                ++introductions;
            } else if (type == UIA_ButtonControlTypeId) {
                if (label == L"Start with local transcription" && can_invoke(element.Get())) {
                    ++local_buttons;
                } else if (label == L"Connect AI" && can_invoke(element.Get())) {
                    ++connect_buttons;
                }
            }
        }
        SysFreeString(name);
    }
    return (introductions == 1 ? 0 : 1) | (local_buttons == 1 ? 0 : 2) | (connect_buttons == 1 ? 0 : 4);
}

int read_welcome(HWND window, DWORD pid, HANDLE process) {
    ComPtr<IUIAutomation2> automation;
    ComPtr<IUIAutomationCondition> condition;
    if (FAILED(CoCreateInstance(__uuidof(CUIAutomation8), nullptr, CLSCTX_INPROC_SERVER,
            IID_PPV_ARGS(automation.GetAddressOf()))) || !automation
        || FAILED(automation->put_ConnectionTimeout(1000))
        || FAILED(automation->put_TransactionTimeout(1000))
        || FAILED(automation->CreateTrueCondition(condition.GetAddressOf())) || !condition) {
        return 4;
    }

    const auto deadline = Clock::now() + std::chrono::seconds(6);
    int missing = 7;
    do {
        if (!matches_panel(window, pid, process)) {
            return 3;
        }
        missing = missing_elements(automation.Get(), condition.Get(), window, pid);
        if (missing == 0) {
            return matches_panel(window, pid, process) ? 0 : 3;
        }
        Sleep(75);
    } while (Clock::now() < deadline);
    return 10 + missing;
}

}  // namespace

int wmain(int argc, wchar_t** argv) {
    if (argc != 3) {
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
            result = read_welcome(window, pid, process);
            CoUninitialize();
        } else {
            result = 4;
        }
    }
    CloseHandle(process);
    return result;
}
