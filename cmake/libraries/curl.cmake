if(NOT USE_HTTP)
    return()
endif()

find_package(CURL REQUIRED)

if(NOT CURL_INCLUDE_DIRS AND TARGET CURL::libcurl)
    get_target_property(CURL_INCLUDE_DIRS CURL::libcurl INTERFACE_INCLUDE_DIRECTORIES)
    if(NOT CURL_INCLUDE_DIRS)
        set(CURL_INCLUDE_DIRS "")
    endif()
endif()

list(APPEND CLIENT_INCLUDE_DIRS ${CURL_INCLUDE_DIRS})

# For some functions like update checker
list(APPEND SERVER_INCLUDE_DIRS ${CURL_INCLUDE_DIRS})
