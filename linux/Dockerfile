# Everything needed to build and test the app on Linux, with a virtual screen and a graphics driver that runs on the
# processor. See run.sh.
FROM rust:1.100-trixie
RUN apt-get update && apt-get install -y --no-install-recommends clang cmake pkg-config ffmpeg \
    libavcodec-dev libavformat-dev libavutil-dev libavfilter-dev libswscale-dev libswresample-dev libasound2-dev \
    libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libx11-xcb-dev libxcb1-dev libfontconfig-dev \
    libvulkan1 mesa-vulkan-drivers xvfb xdotool x11-apps imagemagick fonts-dejavu
WORKDIR /app
