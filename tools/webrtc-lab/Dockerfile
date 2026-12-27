# SPDX-License-Identifier: Apache-2.0
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends python3-gi \
    gir1.2-gst-plugins-bad-1.0 gir1.2-gst-plugins-base-1.0 gstreamer1.0-nice \
    gstreamer1.0-plugins-bad gstreamer1.0-plugins-base gstreamer1.0-plugins-good openssl \
    && rm -rf /var/lib/apt/lists/*
