include_directories(${SOURCE_DIR}/gamespy/common)
include_directories(${SOURCE_DIR}/gamespy/gcdkey)

set(SRCS_common
	${SOURCE_DIR}/gamespy/common/gsAssert.c
	${SOURCE_DIR}/gamespy/common/gsAvailable.c
	${SOURCE_DIR}/gamespy/common/gsDebug.c
	${SOURCE_DIR}/gamespy/common/gsMemory.c
	${SOURCE_DIR}/gamespy/common/gsPlatform.c
	${SOURCE_DIR}/gamespy/common/gsPlatformSocket.c
	${SOURCE_DIR}/gamespy/common/gsPlatformThread.c
	${SOURCE_DIR}/gamespy/common/gsPlatformUtil.c
	${SOURCE_DIR}/gamespy/common/gsStringUtil.c
	${SOURCE_DIR}/gamespy/darray.c
	${SOURCE_DIR}/gamespy/gserver.c
	${SOURCE_DIR}/gamespy/gserverlist.c
	${SOURCE_DIR}/gamespy/hashtable.c
	${SOURCE_DIR}/gamespy/md5c.c
	${SOURCE_DIR}/gamespy/gutil.c
)

set(SRCS_gcdkey
	${SOURCE_DIR}/gamespy/gcdkey/gcdkeyc.c
	${SOURCE_DIR}/gamespy/gcdkey/gcdkeys.c
)

set(SRCS_natneg
	${SOURCE_DIR}/gamespy/natneg/NATify.c
	${SOURCE_DIR}/gamespy/natneg/natneg.c
)

set(SRCS_qr2
	${SOURCE_DIR}/gamespy/qr2/qr2.c
	${SOURCE_DIR}/gamespy/qr2/qr2regkeys.c
)

add_library(gcd_common STATIC ${SRCS_common})
add_library(gcd_key STATIC ${SRCS_gcdkey})
add_library(gcd_natneg STATIC ${SRCS_natneg})
add_library(gcd_qr2 STATIC ${SRCS_qr2})
add_library(gcd INTERFACE)

set_property(TARGET gcd_common gcd_key PROPERTY POSITION_INDEPENDENT_CODE ON)

if(UNIX)
	add_definitions(-D_LINUX=1)
endif()

set(DEPENDENT_LIBS
	gcd_key
	gcd_natneg
	gcd_qr2
)

target_link_libraries(gcd INTERFACE ${DEPENDENT_LIBS})

foreach(LIB ${DEPENDENT_LIBS})
	target_link_libraries(${LIB} PUBLIC gcd_common)
endforeach()

target_link_libraries(gcd_key PRIVATE gcd_qr2)
target_link_libraries(gcd_qr2 PRIVATE gcd_natneg)

list(APPEND CLIENT_LIBRARIES gcd)
list(APPEND SERVER_LIBRARIES gcd)
