#
# C++ <-> Rust FFI integration tests (standalone, no retail gamedata required)
#

if(NOT USE_RUST_CORE)
    return()
endif()

add_executable(test_ffi_engine_checks
    ${CMAKE_SOURCE_DIR}/misc/tests/ffi_engine_checks.cpp
    ${SOURCE_DIR}/qcommon/msg.cpp
    ${SOURCE_DIR}/qcommon/huffman.cpp
    ${SOURCE_DIR}/qcommon/q_shared.c
    ${SOURCE_DIR}/qcommon/q_math.c
    ${SOURCE_DIR}/qcommon/common_light.c
)

target_include_directories(test_ffi_engine_checks PRIVATE
    ${CMAKE_SOURCE_DIR}
    ${SOURCE_DIR}/qcommon
)
target_compile_definitions(test_ffi_engine_checks PRIVATE MOHAA_FFI_STANDALONE_TEST=1)
target_link_libraries(test_ffi_engine_checks PRIVATE mohaa_ffi)
if(UNIX AND NOT APPLE)
    target_link_libraries(test_ffi_engine_checks PRIVATE m)
endif()

add_test(NAME test_ffi_engine_checks COMMAND test_ffi_engine_checks)
set_tests_properties(test_ffi_engine_checks PROPERTIES TIMEOUT 30)
