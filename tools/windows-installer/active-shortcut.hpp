// SPDX-License-Identifier: GPL-3.0-only
#pragma once

#include <Windows.h>

#include <filesystem>
#include <optional>

namespace shakemon::installer {

// Initialize COM on the calling thread. Pass absolute paths in a trusted,
// existing directory and hold the installer-family mutex across the operation.
// The caller verifies the installed launcher and trusted icon before publishing.
// A missing expected target requires an absent link. When replacing, the link
// must still point to the expected launcher with no arguments.
[[nodiscard]] HRESULT PublishActiveShortcut(
    const std::filesystem::path& link_path,
    const std::filesystem::path& launcher_path,
    const std::filesystem::path& icon_path,
    const std::optional<std::filesystem::path>& expected_target = std::nullopt);

// Returns S_OK and an empty target if the link is absent. A present but unreadable
// or unsupported shortcut returns a failure. This does not resolve the link or
// verify any installation state.
[[nodiscard]] HRESULT ReadActiveShortcutTarget(
    const std::filesystem::path& link_path,
    std::optional<std::filesystem::path>& target);

}  // namespace shakemon::installer
