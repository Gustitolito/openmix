# SPDX-License-Identifier: Apache-2.0
cmake_minimum_required(VERSION 3.16)
project(openmix_plugin_omt C)

set(OPENMIX_SDK_DIR "${CMAKE_CURRENT_LIST_DIR}/../../docs/plugin-sdk" CACHE PATH
    "Directory containing openmix_plugin_v1.h")
option(OPENMIX_OMT_TEST_STUB "Build against the in-process libomt test stub" OFF)

find_package(Threads REQUIRED)
add_library(openmix_plugin_omt MODULE openmix_plugin_omt.c)
set_target_properties(openmix_plugin_omt PROPERTIES C_STANDARD 99 C_STANDARD_REQUIRED ON
    C_VISIBILITY_PRESET hidden)
target_include_directories(openmix_plugin_omt PRIVATE "${OPENMIX_SDK_DIR}"
    "${CMAKE_CURRENT_LIST_DIR}/../common")
target_link_libraries(openmix_plugin_omt PRIVATE Threads::Threads ${CMAKE_DL_LIBS})
if(OPENMIX_OMT_TEST_STUB)
  target_compile_definitions(openmix_plugin_omt PRIVATE OPENMIX_OMT_TEST_STUB=1)
endif()
# OpenMix loads openmix_plugin_*.dll, libopenmix_plugin_*.so or libopenmix_plugin_*.dylib.
if(WIN32)
  set_target_properties(openmix_plugin_omt PROPERTIES PREFIX "")
elseif(APPLE)
  set_target_properties(openmix_plugin_omt PROPERTIES SUFFIX ".dylib")
endif()
if(MSVC)
  target_compile_options(openmix_plugin_omt PRIVATE /W4)
else()
  target_compile_options(openmix_plugin_omt PRIVATE -Wall -Wextra)
endif()

install(TARGETS openmix_plugin_omt LIBRARY DESTINATION plugins RUNTIME DESTINATION plugins)
