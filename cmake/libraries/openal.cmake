if(NOT USE_OPENAL)
    return()
endif()

if(NOT BUILD_CLIENT)
    return()
endif()

set(OPENAL_INCLUDE_DIRS "")
set(_OPENAL_HEADER_DIR "")

if(APPLE)
    # On macOS, Apple's deprecated OpenAL.framework lacks OpenAL Soft headers
    # (alext.h, efx.h, efx-presets.h). Search explicitly for OpenAL Soft and
    # never pick OpenAL.framework.
    find_package(PkgConfig QUIET)
    if(PkgConfig_FOUND)
        pkg_check_modules(PC_OPENAL QUIET openal)
    endif()

    if(OPENAL_INCLUDE_DIR AND (EXISTS "${OPENAL_INCLUDE_DIR}/AL/alext.h" OR EXISTS "${OPENAL_INCLUDE_DIR}/alext.h"))
        set(_OPENAL_HEADER_DIR "${OPENAL_INCLUDE_DIR}")
    else()
        if(DEFINED CMAKE_FIND_FRAMEWORK)
            set(_OPENAL_HAD_FIND_FRAMEWORK TRUE)
            set(_OPENAL_SAVED_FIND_FRAMEWORK "${CMAKE_FIND_FRAMEWORK}")
        else()
            set(_OPENAL_HAD_FIND_FRAMEWORK FALSE)
        endif()
        set(CMAKE_FIND_FRAMEWORK NEVER)

        unset(_OPENAL_SOFT_INCLUDE_DIR)
        find_path(_OPENAL_SOFT_INCLUDE_DIR
            NAMES AL/alext.h alext.h
            HINTS
                ENV OPENALDIR
                ${CMAKE_PREFIX_PATH}
                ${PC_OPENAL_INCLUDE_DIRS}
            PATHS
                /opt/homebrew/opt/openal-soft/include
                /usr/local/opt/openal-soft/include
                /opt/homebrew/opt/openal-soft
                /usr/local/opt/openal-soft
                /opt/local
            PATH_SUFFIXES
                include
                include/AL
                AL
            NO_CACHE
        )

        if(_OPENAL_HAD_FIND_FRAMEWORK)
            set(CMAKE_FIND_FRAMEWORK "${_OPENAL_SAVED_FIND_FRAMEWORK}")
        else()
            unset(CMAKE_FIND_FRAMEWORK)
        endif()
        unset(_OPENAL_HAD_FIND_FRAMEWORK)
        unset(_OPENAL_SAVED_FIND_FRAMEWORK)

        if(_OPENAL_SOFT_INCLUDE_DIR)
            set(_OPENAL_HEADER_DIR "${_OPENAL_SOFT_INCLUDE_DIR}")
            set(OPENAL_INCLUDE_DIR "${_OPENAL_SOFT_INCLUDE_DIR}")
        endif()
        unset(_OPENAL_SOFT_INCLUDE_DIR)
    endif()

    if(NOT _OPENAL_HEADER_DIR)
        message(FATAL_ERROR
            "OpenAL Soft headers (alext.h / efx-presets.h) not found on macOS. "
            "Install openal-soft (e.g. `brew install openal-soft`) or pass "
            "-DOPENAL_INCLUDE_DIR=/path/to/openal-soft/include.")
    endif()

    if(NOT USE_OPENAL_DLOPEN)
        if(OPENAL_LIBRARY AND NOT OPENAL_LIBRARY MATCHES "OpenAL\\.framework")
            set(_OPENAL_SOFT_LIBRARY "${OPENAL_LIBRARY}")
        else()
            if(DEFINED CMAKE_FIND_FRAMEWORK)
                set(_OPENAL_HAD_FIND_FRAMEWORK TRUE)
                set(_OPENAL_SAVED_FIND_FRAMEWORK "${CMAKE_FIND_FRAMEWORK}")
            else()
                set(_OPENAL_HAD_FIND_FRAMEWORK FALSE)
            endif()
            set(CMAKE_FIND_FRAMEWORK NEVER)

            unset(_OPENAL_SOFT_LIBRARY)
            find_library(_OPENAL_SOFT_LIBRARY
                NAMES openal
                HINTS
                    ENV OPENALDIR
                    ${CMAKE_PREFIX_PATH}
                    ${PC_OPENAL_LIBRARY_DIRS}
                PATHS
                    /opt/homebrew/opt/openal-soft
                    /usr/local/opt/openal-soft
                    /opt/local
                PATH_SUFFIXES
                    lib
                    lib64
                NO_CACHE
            )

            if(_OPENAL_HAD_FIND_FRAMEWORK)
                set(CMAKE_FIND_FRAMEWORK "${_OPENAL_SAVED_FIND_FRAMEWORK}")
            else()
                unset(CMAKE_FIND_FRAMEWORK)
            endif()
            unset(_OPENAL_HAD_FIND_FRAMEWORK)
            unset(_OPENAL_SAVED_FIND_FRAMEWORK)
        endif()

        if(NOT _OPENAL_SOFT_LIBRARY)
            message(FATAL_ERROR
                "OpenAL Soft library (libopenal) not found on macOS (required when USE_OPENAL_DLOPEN=OFF). "
                "Install openal-soft (e.g. `brew install openal-soft`) or set -DUSE_OPENAL_DLOPEN=ON.")
        endif()
        set(OPENAL_LIBRARY "${_OPENAL_SOFT_LIBRARY}")
        unset(_OPENAL_SOFT_LIBRARY)
    endif()
else()
    if(USE_OPENAL_DLOPEN)
        find_package(OpenAL QUIET)
        if(OPENAL_INCLUDE_DIR AND (
            EXISTS "${OPENAL_INCLUDE_DIR}/AL/alext.h" OR
            EXISTS "${OPENAL_INCLUDE_DIR}/alext.h" OR
            EXISTS "${OPENAL_INCLUDE_DIR}/AL/al.h" OR
            EXISTS "${OPENAL_INCLUDE_DIR}/al.h"
        ))
            set(_OPENAL_HEADER_DIR "${OPENAL_INCLUDE_DIR}")
        else()
            set(_OPENAL_TARGET_INCLUDE_DIRS "")
            if(OpenAL_FOUND AND TARGET OpenAL::OpenAL)
                get_target_property(_OPENAL_TARGET_INCLUDE_DIRS OpenAL::OpenAL INTERFACE_INCLUDE_DIRECTORIES)
                if(NOT _OPENAL_TARGET_INCLUDE_DIRS)
                    set(_OPENAL_TARGET_INCLUDE_DIRS "")
                endif()
            endif()

            find_package(PkgConfig QUIET)
            if(PkgConfig_FOUND)
                pkg_check_modules(PC_OPENAL QUIET openal)
            endif()

            unset(_OPENAL_HEADER_DIR)
            find_path(_OPENAL_HEADER_DIR
                NAMES AL/alext.h alext.h AL/al.h al.h
                HINTS
                    ENV OPENALDIR
                    ${CMAKE_PREFIX_PATH}
                    ${_OPENAL_TARGET_INCLUDE_DIRS}
                    ${PC_OPENAL_INCLUDE_DIRS}
                PATH_SUFFIXES
                    include
                    include/AL
                    AL
                NO_CACHE
            )
            unset(_OPENAL_TARGET_INCLUDE_DIRS)
            if(_OPENAL_HEADER_DIR)
                set(OPENAL_INCLUDE_DIR "${_OPENAL_HEADER_DIR}")
            endif()
        endif()

        if(NOT _OPENAL_HEADER_DIR)
            message(FATAL_ERROR
                "OpenAL headers not found. Install OpenAL Soft development headers "
                "(e.g. libopenal-dev) or pass -DOPENAL_INCLUDE_DIR=/path/to/openal/include.")
        endif()
    else()
        find_package(OpenAL REQUIRED)
        set(_OPENAL_HEADER_DIR "${OPENAL_INCLUDE_DIR}")
    endif()
endif()

# Provide both the parent include directory (for <AL/al.h>, <AL/efx-presets.h>)
# and the AL/ directory (for <al.h>, <alc.h>, <alext.h>, <efx.h>, <efx-presets.h>)
# so code/client/qal.h and code/client/snd_openal_new.cpp resolve cleanly.
if(_OPENAL_HEADER_DIR)
    if(EXISTS "${_OPENAL_HEADER_DIR}/AL/alext.h" OR EXISTS "${_OPENAL_HEADER_DIR}/AL/al.h")
        if(NOT _OPENAL_HEADER_DIR STREQUAL "/usr/include")
            list(APPEND OPENAL_INCLUDE_DIRS "${_OPENAL_HEADER_DIR}")
        endif()
        list(APPEND OPENAL_INCLUDE_DIRS "${_OPENAL_HEADER_DIR}/AL")
    else()
        list(APPEND OPENAL_INCLUDE_DIRS "${_OPENAL_HEADER_DIR}")
        get_filename_component(_OPENAL_PARENT_DIR "${_OPENAL_HEADER_DIR}" DIRECTORY)
        if((EXISTS "${_OPENAL_PARENT_DIR}/AL/alext.h" OR EXISTS "${_OPENAL_PARENT_DIR}/AL/al.h")
           AND NOT _OPENAL_PARENT_DIR STREQUAL "/usr/include")
            list(APPEND OPENAL_INCLUDE_DIRS "${_OPENAL_PARENT_DIR}")
        endif()
    endif()
    list(REMOVE_DUPLICATES OPENAL_INCLUDE_DIRS)
endif()

unset(_OPENAL_HEADER_DIR)
unset(_OPENAL_PARENT_DIR)

list(APPEND CLIENT_DEFINITIONS USE_OPENAL)
list(APPEND CLIENT_INCLUDE_DIRS ${OPENAL_INCLUDE_DIRS})

if(USE_OPENAL_DLOPEN)
    list(APPEND CLIENT_DEFINITIONS USE_OPENAL_DLOPEN)
else()
    find_package(Threads REQUIRED)
    list(APPEND CLIENT_LIBRARIES Threads::Threads ${OPENAL_LIBRARY})
endif()
