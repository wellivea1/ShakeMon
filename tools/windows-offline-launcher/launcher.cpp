// SPDX-License-Identifier: GPL-3.0-only
#include <windows.h>
#include <bcrypt.h>
#include <sddl.h>
#include <shellapi.h>

#include <array>
#include <cstdint>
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

void wait_for_peer(const std::wstring& pipe, const Child& daemon) {
    const ULONGLONG start = GetTickCount64();
    while (GetTickCount64() - start < ready_ms) {
        if (WaitForSingleObject(daemon.process.get(), 0) != WAIT_TIMEOUT)
            fail(L"The offline daemon exited before its pipe was ready.");
        const auto raw = CreateFileW(pipe.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr,
            OPEN_EXISTING, SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS, nullptr);
        if (raw != INVALID_HANDLE_VALUE) {
            const Handle connection(raw);
            ULONG owner{};
            if (!GetNamedPipeServerProcessId(connection.get(), &owner)) win(L"Verify offline pipe server");
            if (owner != daemon.pid) fail(L"The offline pipe belongs to a different process.");
            return;
        }
        const DWORD error = GetLastError();
        if (error != ERROR_FILE_NOT_FOUND && error != ERROR_PIPE_BUSY) win(L"Open offline pipe", error);
        Sleep(25);
    }
    fail(L"The offline daemon did not open its local pipe within ten seconds.");
}

// The offline daemon keeps the user's saved location beside the console's
// settings, so a chosen location survives restarts. Without LOCALAPPDATA the
// daemon runs session-only and the console says so.
std::wstring site_registry_path() {
    const DWORD length = GetEnvironmentVariableW(L"LOCALAPPDATA", nullptr, 0);
    if (length < 2) return {};
    std::wstring base(length, wchar_t{});
    const DWORD written = GetEnvironmentVariableW(L"LOCALAPPDATA", base.data(), length);
    if (written == 0 || written >= length) return {};
    base.resize(written);
    return base + LR"(\ShakeMon\monitored-sites.json)";
}

int own(Signals& signals, const Payload& payload) {
    const auto opening = signals.event(false);
    const auto stopping = signals.event(true);
    const auto job = open_handle(CreateJobObjectW(nullptr, nullptr), L"Create offline application job");
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits{};
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if (!SetInformationJobObject(job.get(), JobObjectExtendedLimitInformation, &limits, sizeof limits))
        win(L"Set process cleanup ownership");
    std::array<unsigned char, 16> random{};
    nt(BCryptGenRandom(nullptr, random.data(), static_cast<ULONG>(random.size()), BCRYPT_USE_SYSTEM_PREFERRED_RNG),
       L"Choose a private local endpoint");
    const auto nonce = hex(random);
    const auto pipe = LR"(\\.\pipe\shakemon.offline.)"s + nonce;
    JobStartup startup(job.get());
    const auto instance = L"service.offline."s + nonce;
    const auto sites = site_registry_path();
    const auto daemon =
        sites.empty()
            ? start(startup, payload.daemon, payload.root,
                    {L"--serve", L"--endpoint", pipe, L"--service-instance-id", instance}, CREATE_NO_WINDOW)
            : start(startup, payload.daemon, payload.root,
                    {L"--serve", L"--endpoint", pipe, L"--service-instance-id", instance, L"--site-registry", sites},
                    CREATE_NO_WINDOW);
    if (!SetEnvironmentVariableW(L"EEW_BACKEND_ENDPOINT", pipe.c_str())) win(L"Set console local endpoint");
    Child console;
    auto open_console = [&] {
        wait_for_peer(pipe, daemon);
        console = start(startup, payload.console, payload.root, {L"--bundled-regions", payload.catalog, pins::catalog_sha}, 0);
    };
    open_console();
    for (;;) {
        const HANDLE handles[]{stopping.get(), daemon.process.get(), opening.get(), console.process.get()};
        switch (WaitForMultipleObjects(console.process ? 4 : 3, handles, FALSE, INFINITE)) {
        case WAIT_OBJECT_0:
            if (!TerminateJobObject(job.get(), 0)) win(L"Stop the offline application job");
            if (WaitForSingleObject(daemon.process.get(), stop_ms) != WAIT_OBJECT_0 ||
                (console.process && WaitForSingleObject(console.process.get(), stop_ms) != WAIT_OBJECT_0))
                fail(L"Timed out waiting for the owned offline processes to exit.");
            return 0;
        case WAIT_OBJECT_0 + 1: fail(L"The offline daemon exited while the launcher owned it.");
        case WAIT_OBJECT_0 + 2:
            if (console.process && WaitForSingleObject(console.process.get(), 0) == WAIT_OBJECT_0)
                console.process.reset();
            if (!console.process) open_console();
            break;
        case WAIT_OBJECT_0 + 3: console.process.reset(); break;
        default: win(L"Wait for offline application state");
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
        const DWORD waited = WaitForSingleObject(owner.get(), ready_ms + stop_ms * 2);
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
            MessageBoxW(nullptr, error.c_str(), L"ShakeMon offline launcher", MB_OK | MB_ICONERROR);
        return 1;
    }
}
