if(NOT BUILD_CLIENT OR NOT BUILD_RENDERER_WGPU)
    return()
endif()

if(NOT USE_RENDERER_DLOPEN)
    message(STATUS "Skipping renderer_wgpu: BUILD_RENDERER_WGPU requires USE_RENDERER_DLOPEN=ON")
    return()
endif()

option(MOHAA_NATIVE_CPU "Tune C/C++ and Rust codegen for the host CPU (-mcpu=native / -C target-cpu=native)" OFF)

include(rust)
if(NOT RUST_TARGETS)
    mohaa_resolve_rust_targets()
endif()
mohaa_resolve_rust_native_rustflags(RENDERER_WGPU_NATIVE_RUSTFLAGS)

set(RENDERER_WGPU_BASENAME renderer_wgpu)
set(RENDERER_WGPU_BINARY ${RENDERER_WGPU_BASENAME})
set(RENDERER_WGPU_TARGET_DIR "${CMAKE_BINARY_DIR}/rust-wgpu-target")

if(WIN32)
    set(RENDERER_WGPU_CARGO_FILENAME "renderer_wgpu.dll")
elseif(APPLE)
    set(RENDERER_WGPU_CARGO_FILENAME "librenderer_wgpu.dylib")
else()
    set(RENDERER_WGPU_CARGO_FILENAME "librenderer_wgpu${CMAKE_SHARED_LIBRARY_SUFFIX}")
endif()
set(RENDERER_WGPU_FILENAME "${RENDERER_WGPU_BASENAME}${CMAKE_SHARED_LIBRARY_SUFFIX}")

# Resolve SDL2 include and library directories from CMake's SDL2 configuration
# (covers both USE_INTERNAL_SDL=ON from cmake/libraries/sdl.cmake and find_package(SDL2)).
set(_wgpu_sdl2_inc_candidates "")
if(SDL2_INCLUDE_DIR)
    list(APPEND _wgpu_sdl2_inc_candidates ${SDL2_INCLUDE_DIR})
endif()
if(SDL2_INCLUDE_DIRS)
    list(APPEND _wgpu_sdl2_inc_candidates ${SDL2_INCLUDE_DIRS})
endif()
if(TARGET SDL2::SDL2)
    get_target_property(_wgpu_sdl2_iface_inc SDL2::SDL2 INTERFACE_INCLUDE_DIRECTORIES)
    if(_wgpu_sdl2_iface_inc)
        list(APPEND _wgpu_sdl2_inc_candidates ${_wgpu_sdl2_iface_inc})
    endif()
endif()

set(RENDERER_WGPU_SDL2_INCLUDE_DIR "")
foreach(_dir IN LISTS _wgpu_sdl2_inc_candidates)
    if(_dir MATCHES "\\$<")
        continue()
    endif()
    if(EXISTS "${_dir}/SDL.h")
        set(RENDERER_WGPU_SDL2_INCLUDE_DIR "${_dir}")
        break()
    endif()
endforeach()
if(NOT RENDERER_WGPU_SDL2_INCLUDE_DIR)
    foreach(_dir IN LISTS _wgpu_sdl2_inc_candidates)
        if(NOT _dir MATCHES "\\$<" AND IS_DIRECTORY "${_dir}")
            set(RENDERER_WGPU_SDL2_INCLUDE_DIR "${_dir}")
            break()
        endif()
    endforeach()
endif()

set(RENDERER_WGPU_SDL2_LIB_DIR "")
if(SDL2_LIBDIR AND IS_DIRECTORY "${SDL2_LIBDIR}")
    set(RENDERER_WGPU_SDL2_LIB_DIR "${SDL2_LIBDIR}")
endif()
if(NOT RENDERER_WGPU_SDL2_LIB_DIR AND TARGET SDL2::SDL2)
    foreach(_prop IN ITEMS
        IMPORTED_IMPLIB_RELEASE
        IMPORTED_IMPLIB_RELWITHDEBINFO
        IMPORTED_IMPLIB_MINSIZEREL
        IMPORTED_IMPLIB_DEBUG
        IMPORTED_IMPLIB
        IMPORTED_LOCATION_RELEASE
        IMPORTED_LOCATION_RELWITHDEBINFO
        IMPORTED_LOCATION_MINSIZEREL
        IMPORTED_LOCATION_DEBUG
        IMPORTED_LOCATION)
        get_target_property(_sdl_lib_file SDL2::SDL2 ${_prop})
        if(_sdl_lib_file AND NOT _sdl_lib_file MATCHES "-NOTFOUND$")
            get_filename_component(RENDERER_WGPU_SDL2_LIB_DIR "${_sdl_lib_file}" DIRECTORY)
            break()
        endif()
    endforeach()
endif()
if(NOT RENDERER_WGPU_SDL2_LIB_DIR AND SDL2_LIBRARIES)
    foreach(_item IN LISTS SDL2_LIBRARIES)
        if(TARGET "${_item}" OR _item MATCHES "^-")
            continue()
        endif()
        if(IS_ABSOLUTE "${_item}" AND EXISTS "${_item}")
            get_filename_component(_item_name "${_item}" NAME)
            get_filename_component(_item_dir "${_item}" DIRECTORY)
            if(NOT _item_name MATCHES "SDL2main")
                set(RENDERER_WGPU_SDL2_LIB_DIR "${_item_dir}")
                break()
            elseif(NOT RENDERER_WGPU_SDL2_LIB_DIR)
                set(RENDERER_WGPU_SDL2_LIB_DIR "${_item_dir}")
            endif()
        endif()
    endforeach()
endif()

set(RENDERER_WGPU_BUILD_ENV
    "CARGO_TARGET_DIR=${RENDERER_WGPU_TARGET_DIR}"
    "RUSTC=${RUSTC_EXECUTABLE}")
if(RENDERER_WGPU_NATIVE_RUSTFLAGS)
    list(APPEND RENDERER_WGPU_BUILD_ENV "RUSTFLAGS=${RENDERER_WGPU_NATIVE_RUSTFLAGS}")
    message(STATUS "MOHAA_NATIVE_CPU: enabling RUSTFLAGS='${RENDERER_WGPU_NATIVE_RUSTFLAGS}' for renderer-wgpu")
endif()
if(APPLE)
    list(APPEND RENDERER_WGPU_BUILD_ENV "MACOSX_DEPLOYMENT_TARGET=${CMAKE_OSX_DEPLOYMENT_TARGET}")
endif()
if(RENDERER_WGPU_SDL2_INCLUDE_DIR)
    list(APPEND RENDERER_WGPU_BUILD_ENV "SDL2_INCLUDE_DIR=${RENDERER_WGPU_SDL2_INCLUDE_DIR}")
endif()
if(RENDERER_WGPU_SDL2_LIB_DIR)
    list(APPEND RENDERER_WGPU_BUILD_ENV "SDL2_LIB_DIR=${RENDERER_WGPU_SDL2_LIB_DIR}")
endif()

set(RENDERER_WGPU_CARGO_COMMAND "${CMAKE_COMMAND}" -E env ${RENDERER_WGPU_BUILD_ENV})

set(RENDERER_WGPU_CARGO_COMMANDS "")
set(RENDERER_WGPU_ARTIFACTS "")
foreach(target IN LISTS RUST_TARGETS)
    list(APPEND RENDERER_WGPU_CARGO_COMMANDS
        COMMAND ${RENDERER_WGPU_CARGO_COMMAND} "${CARGO_EXECUTABLE}"
            build --locked --release --target "${target}")
    list(APPEND RENDERER_WGPU_ARTIFACTS
        "${RENDERER_WGPU_TARGET_DIR}/${target}/release/${RENDERER_WGPU_CARGO_FILENAME}")
endforeach()

set(RENDERER_WGPU_OUTPUT "${RENDERER_WGPU_TARGET_DIR}/release/${RENDERER_WGPU_FILENAME}")
set(RENDERER_WGPU_PACK_COMMANDS "")
list(LENGTH RENDERER_WGPU_ARTIFACTS _wgpu_artifact_count)
if(_wgpu_artifact_count GREATER 1)
    find_program(RUST_LIPO_EXECUTABLE lipo REQUIRED)
    list(APPEND RENDERER_WGPU_PACK_COMMANDS
        COMMAND "${CMAKE_COMMAND}" -E make_directory "${RENDERER_WGPU_TARGET_DIR}/release"
        COMMAND "${RUST_LIPO_EXECUTABLE}" -create ${RENDERER_WGPU_ARTIFACTS}
            -output "${RENDERER_WGPU_OUTPUT}.universal"
        COMMAND "${CMAKE_COMMAND}" -E copy_if_different
            "${RENDERER_WGPU_OUTPUT}.universal" "${RENDERER_WGPU_OUTPUT}")
else()
    list(GET RENDERER_WGPU_ARTIFACTS 0 _wgpu_single_artifact)
    list(APPEND RENDERER_WGPU_PACK_COMMANDS
        COMMAND "${CMAKE_COMMAND}" -E make_directory "${RENDERER_WGPU_TARGET_DIR}/release"
        COMMAND "${CMAKE_COMMAND}" -E copy_if_different
            "${_wgpu_single_artifact}" "${RENDERER_WGPU_OUTPUT}")
endif()

add_custom_target(${RENDERER_WGPU_BINARY}_cargo
    ${RENDERER_WGPU_CARGO_COMMANDS}
    BYPRODUCTS ${RENDERER_WGPU_ARTIFACTS}
    WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}/rust/renderer-wgpu"
    VERBATIM)

add_custom_command(
    OUTPUT "${RENDERER_WGPU_OUTPUT}"
    ${RENDERER_WGPU_PACK_COMMANDS}
    DEPENDS ${RENDERER_WGPU_BINARY}_cargo ${RENDERER_WGPU_ARTIFACTS}
    WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}/rust/renderer-wgpu"
    VERBATIM)

add_custom_target(${RENDERER_WGPU_BINARY} ALL
    DEPENDS "${RENDERER_WGPU_OUTPUT}")

# Stage the plugin into the same build output directory as renderer_opengl1.
# When APPLE AND BUILD_MACOS_APP is ON, finish_macos_app() stages it into
# ${CLIENT_BINARY}.app/Contents/MacOS/ and wires the client dependency.
if(NOT (APPLE AND BUILD_MACOS_APP))
    set(RENDERER_WGPU_STAGED_OUTPUT "${CMAKE_BINARY_DIR}/$<CONFIG>/${RENDERER_WGPU_FILENAME}")
    add_custom_command(TARGET ${RENDERER_WGPU_BINARY} POST_BUILD
        COMMAND "${CMAKE_COMMAND}" -E make_directory "${CMAKE_BINARY_DIR}/$<CONFIG>"
        COMMAND "${CMAKE_COMMAND}" -E copy_if_different
            "${RENDERER_WGPU_OUTPUT}" "${RENDERER_WGPU_STAGED_OUTPUT}"
        VERBATIM)

    function(finish_renderer_wgpu)
        if(TARGET ${CLIENT_BINARY})
            add_dependencies(${CLIENT_BINARY} ${RENDERER_WGPU_BINARY})
        endif()
    endfunction()
    list(APPEND POST_CONFIGURE_FUNCTIONS finish_renderer_wgpu)
endif()

install(FILES "${RENDERER_WGPU_OUTPUT}"
    DESTINATION ${INSTALL_LIBDIR_FULL}
    PERMISSIONS OWNER_READ OWNER_WRITE OWNER_EXECUTE GROUP_READ GROUP_EXECUTE WORLD_READ WORLD_EXECUTE)

if(MSVC AND _wgpu_artifact_count EQUAL 1)
    list(GET RUST_TARGETS 0 _wgpu_pdb_target)
    install(FILES "${RENDERER_WGPU_TARGET_DIR}/${_wgpu_pdb_target}/release/renderer_wgpu.pdb"
        DESTINATION ${INSTALL_LIBDIR_FULL}
        OPTIONAL)
endif()
