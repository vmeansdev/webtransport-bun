cmake_minimum_required(VERSION 3.16)
project(webtransport_echo C)
set(CMAKE_C_STANDARD 11)

# With the archive unpacked at <dir>: cmake -B build -DCMAKE_PREFIX_PATH=<dir>
find_package(webtransport CONFIG REQUIRED)

add_executable(echo echo.c)
target_link_libraries(echo PRIVATE webtransport::webtransport)

add_executable(echo_static echo.c)
target_link_libraries(echo_static PRIVATE webtransport::static)
