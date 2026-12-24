# SPDX-License-Identifier: Apache-2.0
# Builds every OpenMix reference plugin. None of them links a vendor SDK.
cmake_minimum_required(VERSION 3.16)
project(openmix_reference_plugins C)

add_subdirectory(omt-libomt)
add_subdirectory(ndi-bridge)
add_subdirectory(sdi-decklink)
