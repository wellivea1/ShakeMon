// SPDX-License-Identifier: GPL-3.0-only
#include <windows.h>
#include <bcrypt.h>
#include <sddl.h>
#include <shellapi.h>

#include <algorithm>
#include <array>
#include <cstdint>
#include <cwchar>
#include <memory>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

#include "payload_pins.hpp"

namespace {
using namespace std::literals;
constexpr DWORD ready_ms = 10'000;
constexpr DWORD stop_ms = 5'000;
constexpr DWORD drain_ms = 20'000;
constexpr DWORD prepare_ms = 120'000;
constexpr DWORD live_ready_ms = 45'000;
struct Close { void operator()(HANDLE value) const { CloseHandle(value); } };
using Handle = std::unique_ptr<void, Close>;
struct LocalFreePtr { void operator()(void* value) const { LocalFree(value); } };
using Local = std::unique_ptr<void, LocalFreePtr>;

[[noreturn]] void fail(std::wstring message) { throw message; }
[[noreturn]] void win(std::wstring_view operation, DWORD error = GetLastError()) {
    fail(std::wstring(operation) + L" (Windows error " + std::to_wstring(error) + L").");
}
Handle open_handle(HANDLE raw, std::wstring_view operation) {
    if (!raw || raw == INVALID_HANDLE_VALUE) win(operation);
    return Handle(raw);
}
void nt(NTSTATUS status, std::wstring_view operation) {
    if (status < 0) fail(std::wstring(operation) + L" (CNG status " + std::to_wstring(status) + L").");
}
std::wstring hex(const auto& bytes) {
    std::wstring value;
    for (const auto byte : bytes) {
        value.push_back(L"0123456789abcdef"[byte >> 4]);
        value.push_back(L"0123456789abcdef"[byte & 15]);
    }
    return value;
}

class Sha256 {
    BCRYPT_HASH_HANDLE handle_{};
public:
    Sha256() { nt(BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &handle_, nullptr, 0, nullptr, 0, 0), L"Create SHA-256"); }
    Sha256(const Sha256&) = delete;
    Sha256& operator=(const Sha256&) = delete;
    ~Sha256() { BCryptDestroyHash(handle_); }
    void update(unsigned char* data, unsigned long size) { nt(BCryptHashData(handle_, data, size, 0), L"Hash bytes"); }
    std::wstring finish() {
        std::array<unsigned char, 32> value{};
        nt(BCryptFinishHash(handle_, value.data(), static_cast<ULONG>(value.size()), 0), L"Finish SHA-256");
        return hex(value);
    }
};

struct LauncherDirectory { std::wstring path; Handle identity; };
LauncherDirectory module_directory() {
    std::vector<wchar_t> module(32'768);
    const DWORD size = GetModuleFileNameW(nullptr, module.data(), static_cast<DWORD>(module.size()));
    if (!size || size >= module.size()) win(L"Locate launcher");
    const std::wstring path(module.data(), size);
    const auto parent = path.substr(0, path.find_last_of(L'\\'));
    auto directory = open_handle(
        CreateFileW(parent.c_str(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE,
                    nullptr, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, nullptr), L"Open launcher directory");
    const DWORD length = GetFinalPathNameByHandleW(directory.get(), module.data(),
                                                   static_cast<DWORD>(module.size()), FILE_NAME_NORMALIZED);
    if (!length || length >= module.size()) win(L"Resolve launcher directory");
    std::wstring canonical(module.data(), length);
    if (!canonical.starts_with(LR"(\\?\)") || canonical.size() < 7 || canonical[5] != L':' ||
        GetDriveTypeW(canonical.substr(4, 3).c_str()) != DRIVE_FIXED) {
        fail(L"The offline payload requires a local fixed-volume installation.");
    }
    return {std::move(canonical), std::move(directory)};
}

// Read without sharing writes or deletes. Keep these handles for the lifetime of
// the owner so file replacement cannot separate a successful pin from startup.
Handle pinned_file(const std::wstring& path, std::uint64_t size, std::wstring_view expected) {
    const auto label = path.substr(path.find_last_of(L'\\') + 1);
    auto file = open_handle(CreateFileW(path.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr,
                                        OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT, nullptr),
                            L"Open " + label);
    FILE_ATTRIBUTE_TAG_INFO attributes{};
    if (!GetFileInformationByHandleEx(file.get(), FileAttributeTagInfo, &attributes, sizeof attributes))
        win(L"Inspect " + label);
    LARGE_INTEGER length{};
    if (!GetFileSizeEx(file.get(), &length)) win(L"Inspect size of " + label);
    if ((attributes.FileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY)) != 0 ||
        length.QuadPart < 0 || static_cast<std::uint64_t>(length.QuadPart) != size) {
        fail(L"Unexpected kind or length for " + label + L".");
    }
    Sha256 hash;
    std::array<unsigned char, 64 * 1024> buffer{};
    for (;;) {
        DWORD count{};
        if (!ReadFile(file.get(), buffer.data(), static_cast<DWORD>(buffer.size()), &count, nullptr))
            win(L"Read " + label);
        if (!count) break;
        hash.update(buffer.data(), count);
    }
    if (hash.finish() != expected) fail(L"The SHA-256 pin for " + label + L" does not match.");
    return file;
}

struct Payload {
    LauncherDirectory directory = module_directory();
    const std::wstring& root = directory.path;
    std::wstring daemon = root + L"\\eewd.exe";
    std::wstring console = root + L"\\eew-console.exe";
    std::wstring catalog = root + L"\\regions.json";
    Handle manifest_pin = pinned_file(root + L"\\package-manifest.json", pins::manifest_size, pins::manifest_sha);
    Handle daemon_pin = pinned_file(daemon, pins::daemon_size, pins::daemon_sha);
    Handle console_pin = pinned_file(console, pins::console_size, pins::console_sha);
    Handle catalog_pin = pinned_file(catalog, pins::catalog_size, pins::catalog_sha);
};

// These are same-user, same-session signals for this exact installed directory.
struct Signals {
    std::wstring name;
    Local descriptor;
    SECURITY_ATTRIBUTES attributes{sizeof(SECURITY_ATTRIBUTES), nullptr, FALSE};

    explicit Signals(std::wstring root) {
        HANDLE raw{};
        if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw)) win(L"Read current user token");
        const Handle token(raw);
        DWORD size{};
        GetTokenInformation(token.get(), TokenUser, nullptr, 0, &size);
        if (!size) win(L"Size current user identity");
        std::vector<unsigned char> user(size);
        if (!GetTokenInformation(token.get(), TokenUser, user.data(), size, &size))
            win(L"Read current user identity");
        LPWSTR sid_raw{};
        if (!ConvertSidToStringSidW(reinterpret_cast<TOKEN_USER*>(user.data())->User.Sid, &sid_raw))
            win(L"Represent current user identity");
        const Local sid(sid_raw);
        root += sid_raw;
        Sha256 hash;
        hash.update(reinterpret_cast<unsigned char*>(root.data()), static_cast<ULONG>(root.size() * sizeof(wchar_t)));
        name = L"Local\\ShakeMon.Offline." + hash.finish();
        const auto sddl = L"D:P(A;;GA;;;SY)(A;;GA;;;"s + sid_raw + L")";
        PSECURITY_DESCRIPTOR security{};
        if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.c_str(), SDDL_REVISION_1, &security, nullptr))
            win(L"Build current-user launcher access control");
        descriptor.reset(security);
        attributes.lpSecurityDescriptor = descriptor.get();
    }

    Handle event(bool stop) {
        const auto label = name + (stop ? L".stop" : L".open");
        SetLastError(ERROR_SUCCESS);
        const auto raw = CreateEventW(&attributes, stop ? TRUE : FALSE, FALSE, label.c_str());
        const DWORD error = GetLastError();
        auto owned = open_handle(raw, L"Create owned launcher signal");
        if (error == ERROR_ALREADY_EXISTS) fail(L"An earlier launcher signal is still open. Retry shortly.");
        return owned;
    }

    void signal(bool stop) const {
        const auto label = name + (stop ? L".stop" : L".open");
        const ULONGLONG start = GetTickCount64();
        for (;;) {
            const Handle signal(OpenEventW(EVENT_MODIFY_STATE, FALSE, label.c_str()));
            if (signal) {
                if (!SetEvent(signal.get())) win(L"Signal the offline launcher");
                return;
            }
            const DWORD error = GetLastError();
            if (error != ERROR_FILE_NOT_FOUND || GetTickCount64() - start >= ready_ms)
                win(L"Find the offline launcher signal", error);
            Sleep(25);
        }
    }
};

std::wstring quote(std::wstring_view arg) {
    std::wstring escaped = L"\"";
    std::size_t slashes{};
    for (const wchar_t character : arg) {
        if (character == L'\\') { ++slashes; continue; }
        escaped.append(character == L'"' ? slashes * 2 + 1 : slashes, L'\\');
        slashes = 0;
        escaped.push_back(character);
    }
    escaped.append(slashes * 2, L'\\');
    return escaped + L'"';
}

class JobStartup {
    HANDLE job_;
    std::vector<unsigned char> storage_;
public:
    STARTUPINFOEXW info{};

    explicit JobStartup(HANDLE job) : job_(job) {
        SIZE_T size{};
        InitializeProcThreadAttributeList(nullptr, 1, 0, &size);
        if (!size) win(L"Size the process job attribute");
        storage_.resize(size);
        info.lpAttributeList = reinterpret_cast<PPROC_THREAD_ATTRIBUTE_LIST>(storage_.data());
        info.StartupInfo.cb = sizeof info;
        if (!InitializeProcThreadAttributeList(info.lpAttributeList, 1, 0, &size))
            win(L"Initialize the process job attribute");
        if (!UpdateProcThreadAttribute(info.lpAttributeList, 0, PROC_THREAD_ATTRIBUTE_JOB_LIST,
                                       &job_, sizeof job_, nullptr, nullptr)) {
            const DWORD error = GetLastError();
            DeleteProcThreadAttributeList(info.lpAttributeList);
            win(L"Require atomic job membership at process creation", error);
        }
    }
    JobStartup(const JobStartup&) = delete;
    JobStartup& operator=(const JobStartup&) = delete;
    ~JobStartup() { DeleteProcThreadAttributeList(info.lpAttributeList); }
};

struct Child { Handle process; DWORD pid{}; };
Child start(JobStartup& job, const std::wstring& executable, const std::wstring& root,
            std::initializer_list<std::wstring_view> arguments, DWORD window_flags) {
    std::wstring command = quote(executable);
    for (const auto arg : arguments) { command += L' '; command += quote(arg); }
    PROCESS_INFORMATION created{};
    if (!CreateProcessW(executable.c_str(), command.data(), nullptr, nullptr, FALSE,
                        EXTENDED_STARTUPINFO_PRESENT | window_flags, nullptr, root.c_str(),
                        &job.info.StartupInfo, &created))
        win(L"Start the pinned process in the owned job");
    const Handle thread(created.hThread);
    return {Handle(created.hProcess), created.dwProcessId};
}

// The notification-area icon shows that monitoring continues after the map
// closes. Its menu reopens the map or stops ShakeMon. Without a shell (or if
// any step fails) the launcher runs as before.
class Tray {
public:
    bool open_requested = false;
    bool quit_requested = false;

    Tray() {
        const auto instance = GetModuleHandleW(nullptr);
        taskbar_created_ = RegisterWindowMessageW(L"TaskbarCreated");
        WNDCLASSEXW type{sizeof(WNDCLASSEXW)};
        type.lpfnWndProc = procedure;
        type.hInstance = instance;
        type.lpszClassName = L"ShakeMon.NotificationArea";
        if (!RegisterClassExW(&type) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return;
        window_ = CreateWindowExW(0, type.lpszClassName, L"ShakeMon", WS_OVERLAPPED, 0, 0, 0, 0,
                                  nullptr, nullptr, instance, this);
        if (!window_) return;
        small_ = static_cast<HICON>(LoadImageW(instance, MAKEINTRESOURCEW(1), IMAGE_ICON,
                                               GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), 0));
        large_ = static_cast<HICON>(LoadImageW(instance, MAKEINTRESOURCEW(1), IMAGE_ICON,
                                               GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON), 0));
        show();
    }
    Tray(const Tray&) = delete;
    Tray& operator=(const Tray&) = delete;
    ~Tray() {
        if (shown_) Shell_NotifyIconW(NIM_DELETE, &data_);
        if (window_) DestroyWindow(window_);
        if (small_) DestroyIcon(small_);
        if (large_) DestroyIcon(large_);
    }

    void pump() {
        MSG message{};
        while (PeekMessageW(&message, nullptr, 0, 0, PM_REMOVE)) {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    // Once per session, explain where ShakeMon went when its window closes.
    void notify_background() {
        if (!shown_ || notified_) return;
        notified_ = true;
        NOTIFYICONDATAW info = data_;
        info.uFlags = NIF_INFO;
        info.dwInfoFlags = NIIF_USER | NIIF_LARGE_ICON | NIIF_RESPECT_QUIET_TIME;
        info.hBalloonIcon = large_;
        wcscpy_s(info.szInfoTitle, L"ShakeMon is still monitoring");
        wcscpy_s(info.szInfo, L"Open the map or quit ShakeMon from its icon here.");
        Shell_NotifyIconW(NIM_MODIFY, &info);
    }

private:
    static constexpr UINT callback = WM_APP + 1;
    static constexpr UINT open_item = 1;
    static constexpr UINT quit_item = 2;
    HWND window_{};
    HICON small_{};
    HICON large_{};
    UINT taskbar_created_{};
    NOTIFYICONDATAW data_{sizeof(NOTIFYICONDATAW)};
    bool shown_ = false;
    bool notified_ = false;

    void show() {
        data_.hWnd = window_;
        data_.uID = 1;
        data_.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data_.uCallbackMessage = callback;
        data_.hIcon = small_;
        wcscpy_s(data_.szTip, L"ShakeMon is monitoring");
        shown_ = Shell_NotifyIconW(NIM_ADD, &data_) != FALSE;
        if (!shown_) return;
        data_.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &data_);
    }

    void menu(int x, int y) {
        const HMENU menu = CreatePopupMenu();
        if (!menu) return;
        AppendMenuW(menu, MF_STRING, open_item, L"Open ShakeMon");
        AppendMenuW(menu, MF_SEPARATOR, 0, nullptr);
        AppendMenuW(menu, MF_STRING, quit_item, L"Quit ShakeMon");
        SetMenuDefaultItem(menu, open_item, FALSE);
        SetForegroundWindow(window_);
        const UINT align = GetSystemMetrics(SM_MENUDROPALIGNMENT) ? TPM_RIGHTALIGN : TPM_LEFTALIGN;
        TrackPopupMenuEx(menu, align | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON, x, y, window_, nullptr);
        PostMessageW(window_, WM_NULL, 0, 0);
        DestroyMenu(menu);
    }

    static LRESULT CALLBACK procedure(HWND window, UINT message, WPARAM w, LPARAM l) {
        if (message == WM_NCCREATE) {
            SetWindowLongPtrW(window, GWLP_USERDATA,
                              reinterpret_cast<LONG_PTR>(reinterpret_cast<CREATESTRUCTW*>(l)->lpCreateParams));
        }
        auto* tray = reinterpret_cast<Tray*>(GetWindowLongPtrW(window, GWLP_USERDATA));
        if (!tray) return DefWindowProcW(window, message, w, l);
        if (message == tray->taskbar_created_ && message != 0) {
            tray->show();
            return 0;
        }
        switch (message) {
        case callback:
            switch (LOWORD(l)) {
            case NIN_SELECT:
            case NIN_KEYSELECT: tray->open_requested = true; return 0;
            case WM_CONTEXTMENU:
                tray->menu(static_cast<short>(LOWORD(w)), static_cast<short>(HIWORD(w)));
                return 0;
            default: return 0;
            }
        case WM_COMMAND:
            if (LOWORD(w) == open_item) tray->open_requested = true;
            if (LOWORD(w) == quit_item) tray->quit_requested = true;
            return 0;
        default: return DefWindowProcW(window, message, w, l);
        }
    }
};

// Bring the open map to the front when ShakeMon is opened again.
void focus(const Child& console) {
    struct Search { DWORD pid; HWND found; } search{console.pid, nullptr};
    EnumWindows(
        [](HWND window, LPARAM state) -> BOOL {
            auto* search = reinterpret_cast<Search*>(state);
            DWORD pid{};
            GetWindowThreadProcessId(window, &pid);
            if (pid != search->pid || !IsWindowVisible(window) || GetWindow(window, GW_OWNER)) return TRUE;
            search->found = window;
            return FALSE;
        },
        reinterpret_cast<LPARAM>(&search));
    if (!search.found) return;
    if (IsIconic(search.found)) ShowWindow(search.found, SW_RESTORE);
    SetForegroundWindow(search.found);
}

bool pipe_owned_by(const std::wstring& pipe, const Child& daemon) {
    const auto raw = CreateFileW(pipe.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
        OPEN_EXISTING, SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS, nullptr);
    if (raw != INVALID_HANDLE_VALUE) {
        const Handle connection(raw);
        ULONG owner{};
        if (!GetNamedPipeServerProcessId(connection.get(), &owner)) win(L"Verify ShakeMon pipe server");
        if (owner != daemon.pid) fail(L"The ShakeMon pipe belongs to a different process.");
        return true;
    }
    const DWORD error = GetLastError();
    if (error != ERROR_FILE_NOT_FOUND && error != ERROR_PIPE_BUSY) win(L"Open ShakeMon pipe", error);
    return false;
}

void wait_for_peer(const std::wstring& pipe, const Child& daemon) {
    const ULONGLONG start = GetTickCount64();
    while (GetTickCount64() - start < ready_ms) {
        if (WaitForSingleObject(daemon.process.get(), 0) != WAIT_TIMEOUT)
            fail(L"The ShakeMon service exited before its pipe was ready.");
        if (pipe_owned_by(pipe, daemon)) return;
        Sleep(25);
    }
    fail(L"The ShakeMon service did not open its local pipe within ten seconds.");
}

std::wstring settings_folder() {
    const DWORD length = GetEnvironmentVariableW(L"LOCALAPPDATA", nullptr, 0);
    if (length < 2) return {};
    std::wstring base(length, wchar_t{});
    const DWORD written = GetEnvironmentVariableW(L"LOCALAPPDATA", base.data(), length);
    if (written == 0 || written >= length) return {};
    base.resize(written);
    const auto folder = base + LR"(\ShakeMon)";
    if (!CreateDirectoryW(folder.c_str(), nullptr) && GetLastError() != ERROR_ALREADY_EXISTS)
        return {};
    return folder;
}

bool write_small_file(const std::wstring& path, std::string_view contents) {
    auto raw = CreateFileW(path.c_str(), GENERIC_WRITE, FILE_SHARE_READ, nullptr, CREATE_ALWAYS,
                           FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT, nullptr);
    if (raw == INVALID_HANDLE_VALUE) return false;
    const Handle file(raw);
    const auto length = static_cast<DWORD>(contents.size());
    DWORD written{};
    return WriteFile(file.get(), contents.data(), length, &written, nullptr) && written == length;
}

// The console reads only this owner's transient status. The stop marker is
// unique to the same owner and is removed before a successor starts.
struct OwnerFiles {
    std::wstring folder = settings_folder();
    std::wstring sites;
    std::wstring status;
    std::wstring pending_status;
    std::wstring stop;

    explicit OwnerFiles(const std::wstring& nonce) {
        if (folder.empty()) return;
        sites = folder + LR"(\monitored-sites.json)";
        if (!pins::allow_installed_live) return;
        const auto base = folder + LR"(\runtime-)" + nonce;
        status = base + L".status";
        pending_status = status + L".new";
        stop = base + L".stop";
        if (!publish("checking")) {
            DeleteFileW(pending_status.c_str());
            status.clear();
            stop.clear();
        }
    }
    OwnerFiles(const OwnerFiles&) = delete;
    OwnerFiles& operator=(const OwnerFiles&) = delete;
    ~OwnerFiles() {
        if (!status.empty()) {
            DeleteFileW(stop.c_str());
            DeleteFileW(status.c_str());
            DeleteFileW(pending_status.c_str());
        }
    }
    bool publish(std::string_view value) const {
        return !status.empty() && write_small_file(pending_status, value) &&
            MoveFileExW(pending_status.c_str(), status.c_str(), MOVEFILE_REPLACE_EXISTING);
    }
};

struct PreferenceStamp {
    std::uint64_t written{};
    std::uint64_t created{};
    std::uint64_t size{};
    DWORD attributes{};
    DWORD error{};
    bool operator==(const PreferenceStamp&) const = default;
};

std::uint64_t words(DWORD high, DWORD low) {
    return (static_cast<std::uint64_t>(high) << 32) | low;
}

PreferenceStamp preference_stamp(const std::wstring& path) {
    WIN32_FILE_ATTRIBUTE_DATA data{};
    if (!GetFileAttributesExW(path.c_str(), GetFileExInfoStandard, &data))
        return {.error = GetLastError()};
    return {
        .written = words(data.ftLastWriteTime.dwHighDateTime, data.ftLastWriteTime.dwLowDateTime),
        .created = words(data.ftCreationTime.dwHighDateTime, data.ftCreationTime.dwLowDateTime),
        .size = words(data.nFileSizeHigh, data.nFileSizeLow),
        .attributes = data.dwFileAttributes,
    };
}

std::array<PreferenceStamp, 3> preferences(const OwnerFiles& files) {
    return {preference_stamp(files.folder + LR"(\startup-region.json)"),
            preference_stamp(files.folder + LR"(\live-data.json)"),
            preference_stamp(files.folder + LR"(\station-coverage.json)")};
}

void terminate_child(const Child& child) {
    if (WaitForSingleObject(child.process.get(), 0) == WAIT_OBJECT_0) return;
    if (!TerminateProcess(child.process.get(), 1) &&
        WaitForSingleObject(child.process.get(), 0) != WAIT_OBJECT_0)
        win(L"Stop the owned ShakeMon process");
    if (WaitForSingleObject(child.process.get(), stop_ms) != WAIT_OBJECT_0)
        fail(L"Timed out waiting for the owned ShakeMon process to exit.");
}

void stop_daemon(const OwnerFiles& files, const Child& daemon) {
    if (WaitForSingleObject(daemon.process.get(), 0) == WAIT_OBJECT_0) return;
    if (!files.stop.empty()) {
        if (!write_small_file(files.stop, "")) win(L"Request ShakeMon service shutdown");
        if (WaitForSingleObject(daemon.process.get(), drain_ms) != WAIT_OBJECT_0)
            fail(L"ShakeMon did not finish saving in time. Reopen ShakeMon before retrying maintenance.");
        if (!DeleteFileW(files.stop.c_str())) win(L"Remove the handled stop request");
    } else {
        terminate_child(daemon);
    }
}

// The pinned Rust daemon strictly reads and versions the preferences. These
// are its installed preparation outcomes, not matches on untrusted JSON text.
std::string_view offline_status(DWORD code) {
    switch (code) {
    case 10: return "choose-region";
    case 11: return "disabled";
    case 12: return "unsupported";
    case 13: return "preferences-failed";
    case 14: return "metadata-failed";
    case 15: return "metadata-network";
    case 16: return "metadata-rejected";
    case 17: return "setup-storage";
    case 18: return "setup-busy";
    case 19: return "coverage-empty";
    case 20: return "coverage-catalog";
    case 21: return "coverage-metadata";
    default: return "prepare-service-failed";
    }
}

int own(Signals& signals, const Payload& payload) {
    const auto opening = signals.event(false);
    const auto stopping = signals.event(true);
    const auto job = open_handle(CreateJobObjectW(nullptr, nullptr), L"Create ShakeMon application job");
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits{};
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if (!SetInformationJobObject(job.get(), JobObjectExtendedLimitInformation, &limits, sizeof limits))
        win(L"Set process cleanup ownership");
    std::array<unsigned char, 16> random{};
    nt(BCryptGenRandom(nullptr, random.data(), static_cast<ULONG>(random.size()), BCRYPT_USE_SYSTEM_PREFERRED_RNG),
       L"Choose a private local endpoint");
    const auto nonce = hex(random);
    const auto pipe = LR"(\\.\pipe\shakemon.)"s + nonce;
    JobStartup startup(job.get());
    const OwnerFiles files(nonce);
    unsigned generation{};
    const auto launch_daemon = [&](bool live) {
        const auto instance = L"service.installed."s + nonce + L"." + std::to_wstring(++generation);
        if (live) {
            return start(startup, payload.daemon, payload.root,
                         {L"--serve", L"--endpoint", pipe, L"--service-instance-id", instance,
                          L"--site-registry", files.sites, L"--installed-stop-file", files.stop,
                          L"--installed-live", files.folder}, CREATE_NO_WINDOW);
        }
        if (!files.stop.empty()) {
            return start(startup, payload.daemon, payload.root,
                         {L"--serve", L"--endpoint", pipe, L"--service-instance-id", instance,
                          L"--site-registry", files.sites, L"--installed-stop-file", files.stop}, CREATE_NO_WINDOW);
        }
        if (!files.sites.empty()) {
            return start(startup, payload.daemon, payload.root,
                         {L"--serve", L"--endpoint", pipe, L"--service-instance-id", instance,
                          L"--site-registry", files.sites}, CREATE_NO_WINDOW);
        }
        return start(startup, payload.daemon, payload.root,
                     {L"--serve", L"--endpoint", pipe, L"--service-instance-id", instance}, CREATE_NO_WINDOW);
    };
    auto daemon = launch_daemon(false);
    wait_for_peer(pipe, daemon);
    if (!SetEnvironmentVariableW(L"EEW_BACKEND_ENDPOINT", pipe.c_str()) ||
        !SetEnvironmentVariableW(L"SHAKEMON_INSTALL_RUNTIME_STATUS",
                                 files.status.empty() ? nullptr : files.status.c_str()) ||
        (!files.folder.empty() && !SetEnvironmentVariableW(L"SHAKEMON_CONFIG_DIR", files.folder.c_str())))
        win(L"Set the installed console environment");
    // The map is a console-subsystem program; without CREATE_NO_WINDOW Windows
    // opens a terminal beside it.
    const auto open_console = [&] {
        return start(startup, payload.console, payload.root,
                     {L"--bundled-regions", payload.catalog, pins::catalog_sha}, CREATE_NO_WINDOW);
    };
    auto console = open_console();
    Child preparing;
    ULONGLONG prepare_deadline{};
    ULONGLONG live_deadline{};
    ULONGLONG retry_at{};
    DWORD retry_delay = 15'000;
    const auto schedule_retry = [&] {
        retry_at = GetTickCount64() + retry_delay;
        retry_delay = (std::min)(retry_delay * 2, 300'000UL);
    };
    bool live = false;
    bool restarted_offline = false;
    auto observed = preferences(files);
    const auto begin_preparation = [&] {
        retry_at = 0;
        if (files.status.empty()) return;
        if (!files.publish("checking")) return;
        try {
            preparing = start(startup, payload.daemon, payload.root,
                              {L"--prepare-installed-live", files.folder}, CREATE_NO_WINDOW);
            prepare_deadline = GetTickCount64() + prepare_ms;
        } catch (const std::wstring&) {
            files.publish("prepare-service-failed");
        }
    };
    const auto restore_offline = [&](std::string_view reason) {
        daemon = launch_daemon(false);
        wait_for_peer(pipe, daemon);
        files.publish(reason);
    };
    begin_preparation();
    Tray tray;
    for (;;) {
        const HANDLE handles[]{stopping.get(), opening.get(), daemon.process.get(), console.process.get()};
        const DWORD count = console.process ? 4 : 3;
        DWORD signaled = MsgWaitForMultipleObjects(count, handles, FALSE, 250, QS_ALLINPUT);
        if (signaled == WAIT_OBJECT_0 + count) {
            tray.pump();
            signaled = WAIT_TIMEOUT;
        }
        if (tray.quit_requested && signaled == WAIT_TIMEOUT) {
            signaled = WAIT_OBJECT_0;
        } else if (tray.open_requested && signaled == WAIT_TIMEOUT) {
            tray.open_requested = false;
            signaled = WAIT_OBJECT_0 + 1;
        }
        switch (signaled) {
        case WAIT_OBJECT_0:
            if (preparing.process) terminate_child(preparing);
            stop_daemon(files, daemon);
            if (!TerminateJobObject(job.get(), 0)) win(L"Close the ShakeMon application job");
            if (console.process && WaitForSingleObject(console.process.get(), stop_ms) != WAIT_OBJECT_0)
                fail(L"Timed out waiting for the ShakeMon window to close.");
            return 0;
        case WAIT_OBJECT_0 + 1:
            if (console.process && WaitForSingleObject(console.process.get(), 0) == WAIT_OBJECT_0)
                console.process.reset();
            if (!console.process) console = open_console();
            else focus(console);
            break;
        case WAIT_OBJECT_0 + 2:
            if (live) {
                live = false;
                live_deadline = 0;
                restore_offline("service-failed");
                restarted_offline = false;
            } else if (!restarted_offline) {
                restore_offline("offline-recovered");
                restarted_offline = true;
            } else {
                fail(L"The offline service exited again after it restarted.");
            }
            break;
        case WAIT_OBJECT_0 + 3:
            console.process.reset();
            tray.notify_background();
            break;
        case WAIT_TIMEOUT: break;
        default: win(L"Wait for ShakeMon application state");
        }

        if (files.status.empty()) continue;
        const auto current = preferences(files);
        if (current != observed) {
            observed = current;
            retry_delay = 15'000;
            if (preparing.process) {
                terminate_child(preparing);
                preparing.process.reset();
            }
            if (live) {
                files.publish("checking");
                stop_daemon(files, daemon);
                live = false;
                live_deadline = 0;
                restore_offline("checking");
            }
            begin_preparation();
        } else if (retry_at != 0 && GetTickCount64() >= retry_at && !preparing.process && !live) {
            begin_preparation();
        }
        if (preparing.process) {
            const auto waited = WaitForSingleObject(preparing.process.get(), 0);
            if (waited == WAIT_OBJECT_0) {
                DWORD code = 1;
                if (!GetExitCodeProcess(preparing.process.get(), &code)) code = 1;
                preparing.process.reset();
                if (code == 0) {
                    files.publish("starting");
                    stop_daemon(files, daemon);
                    try {
                        daemon = launch_daemon(true);
                        live = true;
                        live_deadline = GetTickCount64() + live_ready_ms;
                    } catch (const std::wstring&) {
                        restore_offline("service-failed");
                    }
                } else {
                    files.publish(offline_status(code));
                    if (code == 15 || code == 16 || code == 18) schedule_retry();
                }
            } else if (waited == WAIT_FAILED || GetTickCount64() >= prepare_deadline) {
                terminate_child(preparing);
                preparing.process.reset();
                files.publish("metadata-timeout");
                schedule_retry();
            }
        }
        if (live_deadline != 0) {
            bool ready = false;
            try {
                ready = pipe_owned_by(pipe, daemon);
            } catch (const std::wstring&) {
                live_deadline = GetTickCount64();
            }
            if (ready) {
                live_deadline = 0;
                files.publish("live");
            } else if (GetTickCount64() >= live_deadline) {
                stop_daemon(files, daemon);
                live = false;
                live_deadline = 0;
                restore_offline("service-failed");
            }
        }
    }
}

enum class Action { Open, Check, Stop };
int run(Action action) {
    // Stop can retire an already running owner even if a missing payload file
    // prevents a new launch. It needs only the exact directory and user object.
    if (action == Action::Stop) {
        const auto directory = module_directory();
        Signals signals(directory.path);
        const auto label = signals.name + L".owner";
        const Handle owner(OpenMutexW(SYNCHRONIZE | MUTEX_MODIFY_STATE, FALSE, label.c_str()));
        if (!owner) {
            const DWORD error = GetLastError();
            if (error == ERROR_FILE_NOT_FOUND) return 0;
            win(L"Locate the offline launcher owner", error);
        }
        signals.signal(true);
        const DWORD waited = WaitForSingleObject(owner.get(), ready_ms + drain_ms + stop_ms * 2);
        if (waited != WAIT_OBJECT_0 && waited != WAIT_ABANDONED)
            fail(L"The offline launcher did not release ownership in time.");
        if (!ReleaseMutex(owner.get())) win(L"Release observed launcher ownership");
        return 0;
    }
    const Payload payload;
    if (action == Action::Check) return 0;
    Signals signals(payload.root);
    const auto label = signals.name + L".owner";
    SetLastError(ERROR_SUCCESS);
    const auto raw = CreateMutexW(&signals.attributes, TRUE, label.c_str());
    const DWORD observed = GetLastError();
    const auto owner = open_handle(raw, L"Claim offline launcher ownership");
    if (observed == ERROR_ALREADY_EXISTS) {
        // Let the running owner bring its map to the front.
        AllowSetForegroundWindow(ASFW_ANY);
        signals.signal(false);
        return 0;
    }
    int result{};
    try {
        result = own(signals, payload);
    } catch (...) {
        ReleaseMutex(owner.get());
        throw;
    }
    if (!ReleaseMutex(owner.get())) win(L"Release closed launcher ownership");
    return result;
}
} // namespace

int WINAPI wWinMain(HINSTANCE, HINSTANCE, PWSTR, int) {
    // Sharp notification-area icon and messages at display scaling.
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    Action action = Action::Open;
    try {
        int count{};
        const Local argv(CommandLineToArgvW(GetCommandLineW(), &count));
        if (!argv) win(L"Read launcher arguments");
        const auto args = static_cast<LPWSTR*>(argv.get());
        if (count == 2 && std::wstring_view(args[1]) == L"--check-payload") action = Action::Check;
        else if (count == 2 && std::wstring_view(args[1]) == L"--stop") action = Action::Stop;
        else if (count != 1) fail(L"Expected no arguments, --check-payload, or --stop.");
        return run(action);
    } catch (const std::wstring& error) {
        OutputDebugStringW(error.c_str());
        if (action != Action::Check)
            MessageBoxW(nullptr, error.c_str(), L"ShakeMon launcher", MB_OK | MB_ICONERROR);
        return 1;
    }
}
