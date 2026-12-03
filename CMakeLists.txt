cmake_minimum_required(VERSION 3.16)
project(sync_pi VERSION 0.5.0 LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

# OpenCPN source tree: only include/ocpn_plugin.h is used.
set(OCPN_SRC_DIR "$ENV{HOME}/dev/OpenCPN" CACHE PATH "OpenCPN source tree")

find_package(wxWidgets REQUIRED COMPONENTS core base aui xml)
include(${wxWidgets_USE_FILE})
find_package(RapidJSON REQUIRED)

# The network core is written in Rust (core/): a static library behind the C
# interface in core/sync-ffi/include/sync_core.h. Cargo decides by itself
# whether anything needs rebuilding.
find_program(CARGO cargo HINTS "$ENV{HOME}/.cargo/bin" REQUIRED)
set(SYNC_CORE_DIR "${CMAKE_CURRENT_SOURCE_DIR}/core")
set(SYNC_CORE_LIB "${SYNC_CORE_DIR}/target/release/libsynccore.a")
add_custom_target(sync_core ALL
  COMMAND ${CARGO} build --release -p sync-ffi
  WORKING_DIRECTORY "${SYNC_CORE_DIR}"
  BYPRODUCTS "${SYNC_CORE_LIB}"
  COMMENT "Building the Rust core"
  USES_TERMINAL)

add_library(sync_pi SHARED src/sync_pi.cpp)
add_dependencies(sync_pi sync_core)
target_include_directories(sync_pi PRIVATE ${OCPN_SRC_DIR}/include src
  "${SYNC_CORE_DIR}/sync-ffi/include"
  ${RapidJSON_INCLUDE_DIRS} ${RAPIDJSON_INCLUDE_DIRS})
target_compile_definitions(sync_pi PRIVATE
  SYNC_PI_VERSION_MAJOR=${PROJECT_VERSION_MAJOR}
  SYNC_PI_VERSION_MINOR=${PROJECT_VERSION_MINOR}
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
  set(OCPN_APP "$ENV{HOME}/.local/opt/opencpn/bin/OpenCPN.app" CACHE PATH
      "Source-built OpenCPN.app the plugin is installed into")
  set(OCPN_USER_DIR "$ENV{HOME}/Library/Application Support/OpenCPN/Contents")
  install(TARGETS sync_pi LIBRARY DESTINATION "${OCPN_APP}/Contents/PlugIns")
  install(DIRECTORY data/
          DESTINATION "${OCPN_USER_DIR}/SharedSupport/plugins/sync_pi/data")
else()
  target_link_options(sync_pi PRIVATE -Wl,--gc-sections)
  target_link_libraries(sync_pi PRIVATE ${wxWidgets_LIBRARIES} pthread dl m)
  install(TARGETS sync_pi LIBRARY DESTINATION lib/opencpn)
  install(DIRECTORY data/ DESTINATION share/opencpn/plugins/sync_pi/data)
endif()
