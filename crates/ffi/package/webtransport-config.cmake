# webtransport::webtransport is the shared library, webtransport::static the
# static one.
get_filename_component(_webtransport_root "${CMAKE_CURRENT_LIST_DIR}/../../.." ABSOLUTE)

if(NOT TARGET webtransport::webtransport)
  add_library(webtransport::webtransport SHARED IMPORTED)
  set_target_properties(webtransport::webtransport PROPERTIES
    IMPORTED_LOCATION "${_webtransport_root}/@SHARED@"
    INTERFACE_INCLUDE_DIRECTORIES "${_webtransport_root}/include")
  if(WIN32)
    set_target_properties(webtransport::webtransport PROPERTIES
      IMPORTED_IMPLIB "${_webtransport_root}/@IMPORT@")
  else()
    get_filename_component(_webtransport_soname "@SHARED@" NAME)
    if(APPLE)
      set(_webtransport_soname "@rpath/${_webtransport_soname}")
    endif()
    set_target_properties(webtransport::webtransport PROPERTIES
      IMPORTED_SONAME "${_webtransport_soname}")
  endif()

  add_library(webtransport::static STATIC IMPORTED)
  set_target_properties(webtransport::static PROPERTIES
    IMPORTED_LOCATION "${_webtransport_root}/@STATIC@"
    INTERFACE_COMPILE_DEFINITIONS WT_STATIC
    INTERFACE_INCLUDE_DIRECTORIES "${_webtransport_root}/include")
  set_property(TARGET webtransport::static PROPERTY
    INTERFACE_LINK_LIBRARIES @CMAKE_NEEDS@)
endif()
