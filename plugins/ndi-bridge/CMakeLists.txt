# SPDX-License-Identifier: Apache-2.0
cmake_minimum_required(VERSION 3.16)
project(openmix_plugin_ndi C)

set(OPENMIX_SDK_DIR "${CMAKE_CURRENT_LIST_DIR}/../../docs/plugin-sdk" CACHE PATH
    "Directory containing openmix_plugin_v1.h")

find_package(Threads REQUIRED)
add_library(openmix_plugin_ndi MODULE openmix_plugin_ndi.c)
set_target_properties(openmix_plugin_ndi PROPERTIES C_STANDARD 99 C_STANDARD_REQUIRED ON
    C_VISIBILITY_PRESET hidden)
target_include_directories(openmix_plugin_ndi PRIVATE "${OPENMIX_SDK_DIR}"
    "${CMAKE_CURRENT_LIST_DIR}/../common")
target_link_libraries(openmix_plugin_ndi PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
# OpenMix loads openmix_plugin_*.dll, libopenmix_plugin_*.so or libopenmix_plugin_*.dylib.
if(WIN32)
  set_target_properties(openmix_plugin_ndi PROPERTIES PREFIX "")
elseif(APPLE)
  set_target_properties(openmix_plugin_ndi PROPERTIES SUFFIX ".dylib")
endif()
if(MSVC)
  target_compile_options(openmix_plugin_ndi PRIVATE /W4)
else()
  target_compile_options(openmix_plugin_ndi PRIVATE -Wall -Wextra)
endif()

install(TARGETS openmix_plugin_ndi LIBRARY DESTINATION plugins RUNTIME DESTINATION plugins)
