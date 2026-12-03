cmake_minimum_required(VERSION 3.16)
project(sync_pi VERSION 0.6.0 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)
if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE Release)
endif()

# The plugin API of the oldest OpenCPN supported (5.12, API 1.20). Building
# against it keeps newer calls out.
set(OCPN_API_DIR "${CMAKE_CURRENT_SOURCE_DIR}/opencpn-api" CACHE PATH
    "Directory with ocpn_plugin.h")

# ON: install into the layout of a plugin tarball (see ci/package.sh).
# OFF: install for use on this machine.
option(SYNC_PACKAGE "Lay the installation out for a plugin tarball" OFF)

find_package(wxWidgets REQUIRED COMPONENTS core base aui xml)
include(${wxWidgets_USE_FILE})
find_package(RapidJSON QUIET)
if(NOT RapidJSON_FOUND AND NOT RAPIDJSON_INCLUDE_DIRS)
  # Header-only; fetched where the system has no package of it (Flatpak SDK).
  include(FetchContent)
  FetchContent_Declare(rapidjson
    GIT_REPOSITORY https://github.com/Tencent/rapidjson.git
    GIT_TAG v1.1.0
    GIT_SHALLOW TRUE)
  FetchContent_GetProperties(rapidjson)
  if(NOT rapidjson_POPULATED)
    FetchContent_Populate(rapidjson)
  endif()
  set(RAPIDJSON_INCLUDE_DIRS "${rapidjson_SOURCE_DIR}/include")
endif()

foreach(part core/Cargo.toml client/web/index.html)
  if(NOT EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/${part}")
    message(FATAL_ERROR "${part} is missing: git submodule update --init")
  endif()
endforeach()

# The network core is written in Rust (submodule core/): a static library
# behind the C interface in core/sync-ffi/include/sync_core.h. Cargo decides
# by itself whether anything needs rebuilding. A universal macOS build needs
# the library for both architectures, glued together.
find_program(CARGO cargo HINTS "$ENV{HOME}/.cargo/bin" REQUIRED)
set(SYNC_CORE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/core")
# Build products stay in the build directory: the same sources are built for
# several systems.
set(SYNC_CORE_OUT "${CMAKE_CURRENT_BINARY_DIR}/core")
set(SYNC_RUST_TARGETS "" CACHE STRING "Rust targets to build the core for; empty: this machine's")
if(APPLE AND NOT SYNC_RUST_TARGETS)
  list(LENGTH CMAKE_OSX_ARCHITECTURES arch_count)
  if(arch_count GREATER 1)
    set(SYNC_RUST_TARGETS aarch64-apple-darwin x86_64-apple-darwin)
  endif()
endif()
if(SYNC_RUST_TARGETS)
  set(SYNC_CORE_LIB "${CMAKE_CURRENT_BINARY_DIR}/libsynccore.a")
  set(core_commands "")
  set(core_libs "")
  foreach(target ${SYNC_RUST_TARGETS})
    list(APPEND core_commands
         COMMAND ${CARGO} build --release -p sync-ffi --target ${target}
                 --target-dir "${SYNC_CORE_OUT}")
    list(APPEND core_libs "${SYNC_CORE_OUT}/${target}/release/libsynccore.a")
  endforeach()
  list(LENGTH core_libs lib_count)
  if(lib_count GREATER 1)
    set(core_join COMMAND lipo -create ${core_libs} -output "${SYNC_CORE_LIB}")
  else()
    set(core_join COMMAND ${CMAKE_COMMAND} -E copy ${core_libs} "${SYNC_CORE_LIB}")
  endif()
  add_custom_target(sync_core ALL ${core_commands} ${core_join}
    WORKING_DIRECTORY "${SYNC_CORE_DIR}"
    BYPRODUCTS "${SYNC_CORE_LIB}"
    COMMENT "Building the Rust core"
    USES_TERMINAL)
else()
  set(SYNC_CORE_LIB "${SYNC_CORE_OUT}/release/libsynccore.a")
  add_custom_target(sync_core ALL
    COMMAND ${CARGO} build --release -p sync-ffi --target-dir "${SYNC_CORE_OUT}"
    WORKING_DIRECTORY "${SYNC_CORE_DIR}"
    BYPRODUCTS "${SYNC_CORE_LIB}"
    COMMENT "Building the Rust core"
    USES_TERMINAL)
endif()

add_library(sync_pi SHARED src/sync_pi.cpp)
add_dependencies(sync_pi sync_core)
target_include_directories(sync_pi PRIVATE ${OCPN_API_DIR} src
  "${SYNC_CORE_DIR}/sync-ffi/include"
  ${RapidJSON_INCLUDE_DIRS} ${RAPIDJSON_INCLUDE_DIRS})
target_compile_definitions(sync_pi PRIVATE
  SYNC_PI_VERSION_MAJOR=${PROJECT_VERSION_MAJOR}
  SYNC_PI_VERSION_MINOR=${PROJECT_VERSION_MINOR}
  SYNC_PI_VERSION_PATCH=${PROJECT_VERSION_PATCH}
  RAPIDJSON_HAS_STDSTRING=1)
target_compile_options(sync_pi PRIVATE -Wall -Wno-deprecated-declarations)
target_link_libraries(sync_pi PRIVATE "${SYNC_CORE_LIB}")

if(APPLE)
  # The host app carries its own wxWidgets copy inside the bundle; linking a
  # second one into the plugin would load wx twice. Resolve wx and host
  # symbols from the running OpenCPN instead.
  target_link_options(sync_pi PRIVATE -undefined dynamic_lookup -Wl,-dead_strip)
  target_link_libraries(sync_pi PRIVATE "-framework Security"
    "-framework CoreFoundation" "-framework SystemConfiguration")
  if(SYNC_PACKAGE)
    set(lib_dir "OpenCPN.app/Contents/PlugIns")
    set(data_dir "OpenCPN.app/Contents/SharedSupport/plugins/sync_pi/data")
  else()
    set(OCPN_APP "$ENV{HOME}/.local/opt/opencpn/bin/OpenCPN.app" CACHE PATH
        "Source-built OpenCPN.app the plugin is installed into")
    set(lib_dir "${OCPN_APP}/Contents/PlugIns")
    set(data_dir "$ENV{HOME}/Library/Application Support/OpenCPN/Contents/SharedSupport/plugins/sync_pi/data")
  endif()
else()
  target_link_options(sync_pi PRIVATE -Wl,--gc-sections)
  target_link_libraries(sync_pi PRIVATE ${wxWidgets_LIBRARIES} pthread dl m)
  set(lib_dir "lib/opencpn")
  set(data_dir "share/opencpn/plugins/sync_pi/data")
endif()

install(TARGETS sync_pi LIBRARY DESTINATION "${lib_dir}")
install(DIRECTORY data/ DESTINATION "${data_dir}")
# The web client the gateway serves.
install(DIRECTORY client/web/ DESTINATION "${data_dir}/web")
