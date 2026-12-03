FROM rust:1.96-slim-bookworm AS tools

RUN sed -i 's|http://deb.debian.org|https://deb.debian.org|g' /etc/apt/sources.list.d/debian.sources \
    && apt-get -o Acquire::https::Timeout=15 -o Acquire::Retries=2 update && apt-get install -y --no-install-recommends \
    binutils build-essential ca-certificates curl desktop-file-utils dpkg-dev file \
    libgl1-mesa-dev libwayland-dev libxkbcommon-dev pkg-config \
    && rm -rf /var/lib/apt/lists/*

RUN CARGO_HOME=/tmp/deb-cargo cargo install cargo-deb --version 3.8.0 --locked --root /usr/local \
    && rm -rf /tmp/deb-cargo

RUN curl -fsSL --retry 3 https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage -o /tmp/appimagetool \
    && echo 'ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0  /tmp/appimagetool' | sha256sum -c - \
    && chmod +x /tmp/appimagetool \
    && cd /opt && /tmp/appimagetool --appimage-extract >/dev/null \
    && mv squashfs-root appimagetool && rm /tmp/appimagetool \
    && curl -fsSL --retry 3 https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 -o /opt/appimage-runtime \
    && echo '2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d  /opt/appimage-runtime' | sha256sum -c -

WORKDIR /work

FROM tools AS build
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/work/target/package \
    bash packaging/package-linux.sh

FROM scratch AS artifacts
COPY --from=build /work/target/dist/ /
