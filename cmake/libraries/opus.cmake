if(NOT USE_CODEC_OPUS)
    return()
endif()

if(NOT BUILD_CLIENT)
    return()
endif()

include(utils/disable_warnings)
include(utils/find_include_dirs)

set(INTERNAL_OPUSFILE_DIR ${SOURCE_DIR}/thirdparty/opusfile-0.12)

if(APPLE)
    if(DEFINED ENV{PKG_CONFIG_PATH})
        set(_OPUS_HAD_PKG_CONFIG_PATH TRUE)
        set(_OPUS_SAVED_PKG_CONFIG_PATH "$ENV{PKG_CONFIG_PATH}")
    else()
        set(_OPUS_HAD_PKG_CONFIG_PATH FALSE)
    endif()

    set(_OPUS_PC_LIST "")
    if(DEFINED ENV{PKG_CONFIG_PATH} AND NOT "$ENV{PKG_CONFIG_PATH}" STREQUAL "")
        string(REPLACE ":" ";" _OPUS_PC_LIST "$ENV{PKG_CONFIG_PATH}")
    endif()
    foreach(_OPUS_PC_DIR /opt/homebrew/lib/pkgconfig /usr/local/lib/pkgconfig)
        if(EXISTS "${_OPUS_PC_DIR}" AND NOT "${_OPUS_PC_DIR}" IN_LIST _OPUS_PC_LIST)
            list(APPEND _OPUS_PC_LIST "${_OPUS_PC_DIR}")
        endif()
    endforeach()
    if(_OPUS_PC_LIST)
        string(JOIN ":" _OPUS_PKG_CONFIG_PATH ${_OPUS_PC_LIST})
        set(ENV{PKG_CONFIG_PATH} "${_OPUS_PKG_CONFIG_PATH}")
    endif()
endif()

set(_OPUS_LINK_TARGET "")
set(_OPUS_INCLUDE_DIRS "")
set(_OPUSFILE_LINK_TARGET "")
set(_OPUSFILE_INCLUDE_DIRS "")

# Always resolve system libopus (vendored opus-1.5.2 has been removed)
find_package(PkgConfig QUIET)
if(OPUS_INCLUDE_DIR AND OPUS_LIBRARY)
    if(EXISTS "${OPUS_INCLUDE_DIR}/opus/opus_multistream.h" AND NOT EXISTS "${OPUS_INCLUDE_DIR}/opus_multistream.h")
        set(_OPUS_INCLUDE_DIRS "${OPUS_INCLUDE_DIR}/opus" "${OPUS_INCLUDE_DIR}")
    else()
        set(_OPUS_INCLUDE_DIRS "${OPUS_INCLUDE_DIR}")
    endif()
    set(_OPUS_LINK_TARGET "${OPUS_LIBRARY}")
else()
    if(PkgConfig_FOUND)
        pkg_check_modules(OPUS QUIET IMPORTED_TARGET opus)
    endif()

    if(OPUS_FOUND)
        if(TARGET PkgConfig::OPUS)
            set(_OPUS_LINK_TARGET PkgConfig::OPUS)
        elseif(OPUS_LINK_LIBRARIES)
            set(_OPUS_LINK_TARGET ${OPUS_LINK_LIBRARIES})
        else()
            set(_OPUS_LINK_TARGET ${OPUS_LIBRARIES})
        endif()
        foreach(_OPUS_INC IN LISTS OPUS_INCLUDE_DIRS)
            list(APPEND _OPUS_INCLUDE_DIRS "${_OPUS_INC}")
            if(EXISTS "${_OPUS_INC}/opus/opus_multistream.h" AND NOT EXISTS "${_OPUS_INC}/opus_multistream.h")
                list(APPEND _OPUS_INCLUDE_DIRS "${_OPUS_INC}/opus")
            endif()
        endforeach()
        unset(_OPUS_INC)
    else()
        find_package(Opus CONFIG QUIET)
        if(Opus_FOUND AND TARGET Opus::opus)
            set(_OPUS_LINK_TARGET Opus::opus)
            get_target_property(_OPUS_TARGET_INCS Opus::opus INTERFACE_INCLUDE_DIRECTORIES)
            if(_OPUS_TARGET_INCS)
                foreach(_OPUS_INC IN LISTS _OPUS_TARGET_INCS)
                    list(APPEND _OPUS_INCLUDE_DIRS "${_OPUS_INC}")
                    if(NOT _OPUS_INC MATCHES "\\$<"
                       AND EXISTS "${_OPUS_INC}/opus/opus_multistream.h"
                       AND NOT EXISTS "${_OPUS_INC}/opus_multistream.h")
                        list(APPEND _OPUS_INCLUDE_DIRS "${_OPUS_INC}/opus")
                    endif()
                endforeach()
                unset(_OPUS_INC)
            endif()
            unset(_OPUS_TARGET_INCS)
        else()
            set(_OPUS_HINT_PATHS "")
            if(APPLE)
                list(APPEND _OPUS_HINT_PATHS
                    /opt/homebrew
                    /opt/homebrew/opt/opus
                    /usr/local
                    /usr/local/opt/opus
                    /opt/local
                )
            endif()

            find_path(OPUS_INCLUDE_DIR
                NAMES opus.h opus/opus.h
                HINTS
                    ${CMAKE_PREFIX_PATH}
                PATHS
                    ${_OPUS_HINT_PATHS}
                PATH_SUFFIXES
                    opus
                    include/opus
                    include
            )
            find_library(OPUS_LIBRARY
                NAMES opus
                HINTS
                    ${CMAKE_PREFIX_PATH}
                PATHS
                    ${_OPUS_HINT_PATHS}
                PATH_SUFFIXES
                    lib
                    lib64
            )
            unset(_OPUS_HINT_PATHS)

            if(NOT OPUS_INCLUDE_DIR OR NOT OPUS_LIBRARY)
                if(APPLE)
                    if(_OPUS_HAD_PKG_CONFIG_PATH)
                        set(ENV{PKG_CONFIG_PATH} "${_OPUS_SAVED_PKG_CONFIG_PATH}")
                    else()
                        unset(ENV{PKG_CONFIG_PATH})
                    endif()
                endif()
                message(FATAL_ERROR
                    "System libopus not found. Install libopus (e.g. `brew install opus` on macOS, "
                    "`libopus-dev` on Debian/Ubuntu, or `vcpkg install opus` on Windows), "
                    "pass -DOPUS_INCLUDE_DIR=... -DOPUS_LIBRARY=..., or disable with -DUSE_CODEC_OPUS=OFF.")
            endif()

            # opusfile.h includes <opus_multistream.h>, which lives under .../include/opus
            if(EXISTS "${OPUS_INCLUDE_DIR}/opus/opus_multistream.h" AND NOT EXISTS "${OPUS_INCLUDE_DIR}/opus_multistream.h")
                set(_OPUS_INCLUDE_DIRS "${OPUS_INCLUDE_DIR}/opus" "${OPUS_INCLUDE_DIR}")
            else()
                set(_OPUS_INCLUDE_DIRS "${OPUS_INCLUDE_DIR}")
            endif()
            set(_OPUS_LINK_TARGET "${OPUS_LIBRARY}")
        endif()
    endif()
endif()

if(USE_INTERNAL_OPUS)
    file(GLOB_RECURSE OPUSFILE_SOURCES ${INTERNAL_OPUSFILE_DIR}/*.c)
    disable_warnings(${OPUSFILE_SOURCES})
    find_include_dirs(OPUSFILE_INCLUDE_DIRS ${INTERNAL_OPUSFILE_DIR})
    set(_OPUSFILE_INCLUDE_DIRS ${OPUSFILE_INCLUDE_DIRS})
    list(APPEND CLIENT_LIBRARY_SOURCES ${OPUSFILE_SOURCES})
else()
    if(NOT PkgConfig_FOUND)
        find_package(PkgConfig REQUIRED)
    endif()
    pkg_check_modules(OPUSFILE REQUIRED IMPORTED_TARGET opusfile)
    if(TARGET PkgConfig::OPUSFILE)
        set(_OPUSFILE_LINK_TARGET PkgConfig::OPUSFILE)
    elseif(OPUSFILE_LINK_LIBRARIES)
        set(_OPUSFILE_LINK_TARGET ${OPUSFILE_LINK_LIBRARIES})
    else()
        set(_OPUSFILE_LINK_TARGET ${OPUSFILE_LIBRARIES})
    endif()
    set(_OPUSFILE_INCLUDE_DIRS ${OPUSFILE_INCLUDE_DIRS})
endif()

if(APPLE)
    if(_OPUS_HAD_PKG_CONFIG_PATH)
        set(ENV{PKG_CONFIG_PATH} "${_OPUS_SAVED_PKG_CONFIG_PATH}")
    else()
        unset(ENV{PKG_CONFIG_PATH})
    endif()
    unset(_OPUS_HAD_PKG_CONFIG_PATH)
    unset(_OPUS_SAVED_PKG_CONFIG_PATH)
    unset(_OPUS_PC_LIST)
    unset(_OPUS_PC_DIR)
    unset(_OPUS_PKG_CONFIG_PATH)
endif()

list(APPEND CLIENT_LIBRARIES ${_OPUSFILE_LINK_TARGET} ${_OPUS_LINK_TARGET})
list(APPEND CLIENT_INCLUDE_DIRS ${_OPUS_INCLUDE_DIRS} ${_OPUSFILE_INCLUDE_DIRS})
list(APPEND CLIENT_DEFINITIONS USE_CODEC_OPUS)

unset(_OPUS_LINK_TARGET)
unset(_OPUS_INCLUDE_DIRS)
unset(_OPUSFILE_LINK_TARGET)
unset(_OPUSFILE_INCLUDE_DIRS)
