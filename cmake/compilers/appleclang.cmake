# Apple Clang compiler specific settings

option(MOHAA_NATIVE_CPU "Tune C/C++ and Rust codegen for the host CPU (-mcpu=native / -C target-cpu=native)" OFF)

if(NOT CMAKE_C_COMPILER_ID STREQUAL "AppleClang")
    return()
endif()

set(CMAKE_INSTALL_RPATH "@executable_path")
set(CMAKE_BUILD_WITH_INSTALL_RPATH ON)

if(CMAKE_C_COMPILER_ID MATCHES "Clang" OR CMAKE_C_COMPILER_ID STREQUAL "GNU")
	# Set the visibility to hidden on macOS to prevent shared libraries from
	# using functions in the executable
	# it's ok to hide them because the backtrace on macOS will still print the name of the functions
	add_compile_options(-fvisibility=hidden)
endif()

if(MOHAA_NATIVE_CPU AND NOT CMAKE_CROSSCOMPILING)
	# platforms/macos.cmake runs after compilers/all and defaults an unset
	# CMAKE_OSX_ARCHITECTURES to universal "arm64;x86_64". Only apply host-native
	# CPU flags when explicitly targeting a single architecture matching the host.
	set(_mohaa_osx_archs ${CMAKE_OSX_ARCHITECTURES})
	if(_mohaa_osx_archs)
		list(REMOVE_DUPLICATES _mohaa_osx_archs)
	endif()
	list(LENGTH _mohaa_osx_archs _mohaa_osx_arch_count)
	if(_mohaa_osx_arch_count EQUAL 1)
		list(GET _mohaa_osx_archs 0 _mohaa_osx_arch)
		if(_mohaa_osx_arch STREQUAL "arm64" AND CMAKE_HOST_SYSTEM_PROCESSOR MATCHES "^(arm64|aarch64)$")
			add_compile_options(-mcpu=native)
			message(STATUS "MOHAA_NATIVE_CPU: enabling -mcpu=native for Apple Clang arm64")
		elseif(_mohaa_osx_arch STREQUAL "x86_64" AND CMAKE_HOST_SYSTEM_PROCESSOR MATCHES "^(x86_64|AMD64)$")
			add_compile_options(-march=native)
			message(STATUS "MOHAA_NATIVE_CPU: enabling -march=native for Apple Clang x86_64")
		else()
			message(STATUS "MOHAA_NATIVE_CPU: skipping Apple Clang native CPU tuning (target '${_mohaa_osx_arch}' != host '${CMAKE_HOST_SYSTEM_PROCESSOR}')")
		endif()
	else()
		message(STATUS "MOHAA_NATIVE_CPU: skipping Apple Clang native CPU tuning for universal or unspecified CMAKE_OSX_ARCHITECTURES")
	endif()
endif()
