# SPDX-License-Identifier: GPL-3.0-only
cmake_minimum_required(VERSION 3.24)
project(ShakeMonInstaller LANGUAGES CXX)

if(NOT WIN32 OR NOT MSVC OR NOT CMAKE_SIZEOF_VOID_P EQUAL 8)
    message(FATAL_ERROR "The ShakeMon installer requires Windows x64 MSVC.")
endif()

add_library(shakemon-installer-shortcut STATIC active-shortcut.cpp)
target_include_directories(shakemon-installer-shortcut PUBLIC "${CMAKE_CURRENT_SOURCE_DIR}")
target_compile_features(shakemon-installer-shortcut PUBLIC cxx_std_17)
target_compile_definitions(shakemon-installer-shortcut PRIVATE WIN32_LEAN_AND_MEAN NOMINMAX)
target_compile_options(shakemon-installer-shortcut PRIVATE /W4 /WX /permissive-)
target_link_libraries(shakemon-installer-shortcut PUBLIC ole32 uuid)
