// SPDX-License-Identifier: GPL-3.0-only
#include "active-shortcut.hpp"

#include <ShObjIdl.h>
#include <ShlObj.h>
#include <wrl/client.h>

#include <array>
#include <utility>

namespace shakemon::installer {
namespace {

using std::filesystem::path;
using Microsoft::WRL::ComPtr;
using LinkField = std::array<wchar_t, 32768>;
constexpr DWORD tracking_disabled = SLDF_FORCE_NO_LINKTRACK | SLDF_DISABLE_LINK_PATH_TRACKING |
                                    SLDF_DISABLE_KNOWNFOLDER_RELATIVE_TRACKING;
constexpr DWORD unsupported_link = SLDF_HAS_EXP_SZ | SLDF_HAS_DARWINID |
                                   SLDF_RUNAS_USER | SLDF_RUN_WITH_SHIMLAYER | SLDF_ALLOW_LINK_TO_LINK;

bool EqualPath(const path& first, const path& second) {
    return CompareStringOrdinal(first.c_str(), -1, second.c_str(), -1, TRUE) ==
           CSTR_EQUAL;
}

bool NormalizeAbsolute(const path& input, path& normalized) {
    if (!input.is_absolute() ||
        input.native().find(L'\0') != path::string_type::npos) {
        return false;
    }
    normalized = input.lexically_normal().make_preferred();
    return true;
}

bool NormalizeLink(const path& input, path& normalized) {
    return NormalizeAbsolute(input, normalized) &&
           EqualPath(normalized.extension(), L".lnk");
}

HRESULT OpenShellLink(ComPtr<IShellLinkW>& link, ComPtr<IPersistFile>& persist) {
    const HRESULT result = CoCreateInstance(CLSID_ShellLink, nullptr,
        CLSCTX_INPROC_SERVER, IID_PPV_ARGS(link.GetAddressOf()));
    return FAILED(result) ? result : link.As(&persist);
}

HRESULT LoadShellLink(const path& location, ComPtr<IShellLinkW>& link) {
    ComPtr<IPersistFile> persist;
    const HRESULT result = OpenShellLink(link, persist);
    return FAILED(result) ? result : persist->Load(location.c_str(), STGM_READ);
}

HRESULT ReadTarget(IShellLinkW& link, path& target, bool verify_tracking = false) {
    ComPtr<IShellLinkDataList> data;
    HRESULT result = link.QueryInterface(IID_PPV_ARGS(data.GetAddressOf()));
    if (FAILED(result)) {
        return result;
    }
    DWORD flags = 0;
    result = data->GetFlags(&flags);
    if (FAILED(result)) {
        return result;
    }
    if ((flags & unsupported_link) != 0 ||
        (verify_tracking && (flags & tracking_disabled) != tracking_disabled)) {
        return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    }
    LinkField field{};
    result = link.GetPath(field.data(),
        static_cast<int>(field.size()), nullptr, SLGP_RAWPATH);
    if (FAILED(result)) {
        return result;
    }
    if (result != S_OK || !NormalizeAbsolute(field.data(), target) || !target.has_filename()) {
        return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    }
    field.fill(L'\0');
    const HRESULT arguments = link.GetArguments(field.data(),
        static_cast<int>(field.size()));
    if (FAILED(arguments)) {
        return arguments;
    }
    return field.front() == L'\0' ? S_OK : HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
}

HRESULT InspectTarget(const path& location, std::optional<path>& target) {
    target.reset();
    const DWORD attributes = GetFileAttributesW(location.c_str());
    if (attributes == INVALID_FILE_ATTRIBUTES) {
        const DWORD error = GetLastError();
        return error == ERROR_FILE_NOT_FOUND ? S_OK : HRESULT_FROM_WIN32(error);
    }
    if ((attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)) != 0) {
        return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    }
    ComPtr<IShellLinkW> link;
    HRESULT result = LoadShellLink(location, link);
    if (FAILED(result)) {
        return result;
    }
    path launcher;
    result = ReadTarget(*link.Get(), launcher);
    if (SUCCEEDED(result)) {
        target = std::move(launcher);
    }
    return result;
}

HRESULT CheckExpected(const path& location, const std::optional<path>& expected) {
    std::optional<path> actual;
    const HRESULT result = InspectTarget(location, actual);
    if (FAILED(result)) {
        return result;
    }
    if (!expected) {
        return actual ? HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS) : S_OK;
    }
    return actual && EqualPath(*actual, *expected)
        ? S_OK : HRESULT_FROM_WIN32(ERROR_REVISION_MISMATCH);
}

HRESULT CheckRegularFile(const path& location) {
    const DWORD attributes = GetFileAttributesW(location.c_str());
    if (attributes == INVALID_FILE_ATTRIBUTES) {
        return HRESULT_FROM_WIN32(GetLastError());
    }
    return (attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)) == 0
        ? S_OK : HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
}

struct StagedLink {
    path location;
    bool owned = false;

    ~StagedLink() {
        if (owned) {
            DeleteFileW(location.c_str());
        }
    }
};

HRESULT ReserveStagingFile(const path& directory, StagedLink& staged) {
    GUID id{};
    const HRESULT result = CoCreateGuid(&id);
    if (FAILED(result)) {
        return result;
    }
    std::array<wchar_t, 39> identifier{};
    if (StringFromGUID2(id, identifier.data(), static_cast<int>(identifier.size())) == 0) {
        return E_UNEXPECTED;
    }
    staged.location = directory / (std::wstring(L".shakemon-") + identifier.data() + L".tmp");
    const HANDLE file = CreateFileW(staged.location.c_str(), GENERIC_WRITE, 0,
        nullptr, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, nullptr);
    if (file == INVALID_HANDLE_VALUE) {
        return HRESULT_FROM_WIN32(GetLastError());
    }
    staged.owned = true;
    return CloseHandle(file) ? S_OK : HRESULT_FROM_WIN32(GetLastError());
}

HRESULT WriteStagedLink(const path& location, const path& launcher, const path& icon) {
    ComPtr<IShellLinkW> link;
    ComPtr<IPersistFile> persist;
    HRESULT result = OpenShellLink(link, persist);
    if (SUCCEEDED(result)) {
        result = link->SetPath(launcher.c_str());
    }
    if (SUCCEEDED(result)) {
        result = link->SetWorkingDirectory(launcher.parent_path().c_str());
    }
    if (SUCCEEDED(result)) {
        result = link->SetIconLocation(icon.c_str(), 0);
    }
    ComPtr<IShellLinkDataList> data;
    if (SUCCEEDED(result)) {
        result = link.As(&data);
    }
    DWORD flags = 0;
    if (SUCCEEDED(result)) {
        result = data->GetFlags(&flags);
    }
    if (SUCCEEDED(result)) {
        result = data->SetFlags(flags | tracking_disabled);
    }
    return FAILED(result) ? result : persist->Save(location.c_str(), FALSE);
}

HRESULT VerifyStagedLink(const path& location, const path& launcher, const path& icon) {
    ComPtr<IShellLinkW> link;
    HRESULT result = LoadShellLink(location, link);
    if (FAILED(result)) {
        return result;
    }
    path actual_launcher;
    result = ReadTarget(*link.Get(), actual_launcher, true);
    if (FAILED(result)) {
        return result;
    }
    LinkField field{};
    result = link->GetWorkingDirectory(field.data(), static_cast<int>(field.size()));
    if (FAILED(result)) {
        return result;
    }
    path actual_directory;
    if (!EqualPath(actual_launcher, launcher) ||
        !NormalizeAbsolute(field.data(), actual_directory) ||
        !EqualPath(actual_directory, launcher.parent_path())) {
        return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    }
    field.fill(L'\0');
    int icon_index = 0;
    result = link->GetIconLocation(field.data(), static_cast<int>(field.size()), &icon_index);
    if (FAILED(result)) {
        return result;
    }
    path actual_icon;
    if (icon_index != 0 || !NormalizeAbsolute(field.data(), actual_icon) ||
        !EqualPath(actual_icon, icon)) {
        return HRESULT_FROM_WIN32(ERROR_INVALID_DATA);
    }
    return S_OK;
}

}  // namespace

HRESULT ReadActiveShortcutTarget(const path& link_path, std::optional<path>& target) {
    target.reset();
    path location;
    if (!NormalizeLink(link_path, location)) {
        return E_INVALIDARG;
    }
    return InspectTarget(location, target);
}

HRESULT PublishActiveShortcut(const path& link_path, const path& launcher_path,
    const path& icon_path, const std::optional<path>& expected_target) {
    path location;
    path launcher;
    path icon;
    std::optional<path> expected;
    if (!NormalizeLink(link_path, location) ||
        !NormalizeAbsolute(launcher_path, launcher) || !launcher.has_filename() ||
        !NormalizeAbsolute(icon_path, icon) || !icon.has_filename() ||
        (expected_target && (!NormalizeAbsolute(*expected_target, expected.emplace()) ||
            !expected->has_filename()))) {
        return E_INVALIDARG;
    }
    HRESULT result = CheckExpected(location, expected);
    if (SUCCEEDED(result)) {
        result = CheckRegularFile(launcher);
    }
    if (SUCCEEDED(result)) {
        result = CheckRegularFile(icon);
    }
    if (FAILED(result)) {
        return result;
    }
    StagedLink staged;
    result = ReserveStagingFile(location.parent_path(), staged);
    if (SUCCEEDED(result)) {
        result = WriteStagedLink(staged.location, launcher, icon);
    }
    if (SUCCEEDED(result)) {
        result = VerifyStagedLink(staged.location, launcher, icon);
    }
    if (SUCCEEDED(result)) {
        result = CheckExpected(location, expected);
    }
    if (SUCCEEDED(result)) {
        result = CheckRegularFile(launcher);
    }
    if (SUCCEEDED(result)) {
        result = CheckRegularFile(icon);
    }
    if (FAILED(result)) {
        return result;
    }
    const DWORD flags = MOVEFILE_WRITE_THROUGH | (expected ? MOVEFILE_REPLACE_EXISTING : 0);
    if (!MoveFileExW(staged.location.c_str(), location.c_str(), flags)) {
        return HRESULT_FROM_WIN32(GetLastError());
    }
    staged.owned = false;
    return S_OK;
}

}  // namespace shakemon::installer
