enable_testing()

include(tests/lz77)
if(USE_RUST_CORE)
    include(tests/ffi_engine_checks)
endif()
