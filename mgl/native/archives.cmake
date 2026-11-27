include_guard(GLOBAL)
include(FetchContent)
set(MGL_ARCHIVE_DIR "" CACHE PATH "Directory containing the pinned upstream archives")

function(mgl_archive_url result name repo commit)
    set(url "https://codeload.github.com/${repo}/tar.gz/${commit}")
    if(MGL_ARCHIVE_DIR)
        set(url "${MGL_ARCHIVE_DIR}/${name}.tar.gz")
    endif()
    set(${result} "${url}" PARENT_SCOPE)
endfunction()

function(mgl_source name repo commit digest destination)
    mgl_archive_url(url "${name}" "${repo}" "${commit}")
    FetchContent_Populate(${name} URL "${url}" URL_HASH SHA256=${digest}
        SOURCE_DIR "${destination}")
endfunction()

function(mgl_gfxstream_source result)
    set(commit 5c921810f47e4075b282ec505a13ff29f1afedf1)
    set(source "${CMAKE_CURRENT_BINARY_DIR}/gfxstream-${commit}")
    mgl_source(gfxstream google/gfxstream ${commit}
        c2a0fa7fdbf6647baf1ec5d51f02e21a6e96943e2984ed278bd572ce90560316 "${source}")
    set(${result} "${source}" PARENT_SCOPE)
endfunction()
