# Google ships Linux build-tools for x86-64. Use this on ARM with emulation.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    openjdk-21-jdk-headless curl ca-certificates unzip git libstdc++6 libgl1 \
    libpulse0 libnss3 libx11-6 libxcomposite1 libxcursor1 libxi6 libxtst6 \
    && useradd -m -u 1000 vscode && rm -rf /var/lib/apt/lists/*
ENV ANDROID_HOME=/home/vscode/Android/Sdk JAVA_HOME=/usr/lib/jvm/java-21-openjdk-amd64
ENV PATH=${ANDROID_HOME}/cmdline-tools/latest/bin:${ANDROID_HOME}/platform-tools:${ANDROID_HOME}/emulator:/home/vscode/gradle-9.9.4/bin:${PATH}
COPY --chmod=755 android-sdk /usr/local/bin/cassist-android
USER vscode
RUN cassist-android tools
WORKDIR /project
CMD ["bash"]
