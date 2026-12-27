# syntax=docker/dockerfile:1
#
# Romeka S in one image: the server, and the Caddy origin that terminates TLS,
# serves the admin SPA and serves the media bytes. The server itself has routes
# for neither (`crates/omeka-server/src/lib.rs` mounts /api, /api-context,
# /assets, /s, /health and /ready, and everything else is a 404), so the origin
# is what a browser talks to.
#
# Build from the repository root, not from this directory:
#
#     docker build -f packaging/Dockerfile -t romeka-s:local .
#
# The context is the whole workspace because the Rust and SPA stages compile it.
# packaging/Dockerfile.dockerignore keeps the context small.
#
# The stages in order: the SPA, the Rust binary, the ffmpeg build, the base
# media tools every image shares, the separate full tools image, the office
# document tools, Caddy with its low-port capability, and the runtime that joins
# them. `--target media-tools` builds the tools image alone and
# `--target office-tools` adds LibreOffice to it; `packaging/README.md` says why,
# with the measured size, and how a job calls either.

# Stage 1: the admin SPA bundle.
FROM node:22-bookworm-slim AS web
WORKDIR /web
# The lockfile drives the install, so only a dependency change invalidates this
# layer. `npm ci` refuses a package.json that disagrees with the lockfile.
COPY web/admin/package.json web/admin/package-lock.json ./
RUN npm ci
COPY web/admin/ ./
# `npm run build` is `tsc --noEmit && vite build`, so a type error fails the
# image rather than shipping.
RUN npm run build

# Stage 2: the Rust release binary.
FROM rust:1.94-bookworm AS build
WORKDIR /src
# The dependencies first, from the manifests and empty sources. This layer changes with a
# manifest or the lockfile and not with our code, so a builder that starts empty (CI) reads
# it from its layer cache, where it would lose a cache mount.
COPY Cargo.toml Cargo.lock ./
# The flags the bundled SQLite is built with.
COPY .cargo ./.cargo
COPY --parents crates/*/Cargo.toml ./
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    set -eux; \
    for crate in crates/*; do mkdir "$crate/src"; touch "$crate/src/lib.rs"; done; \
    echo 'fn main() {}' > crates/omeka-cli/src/main.rs; \
    : "cargo also wants a file for each bench and test that a manifest names"; \
    awk -F'"' '/^\[/ { dir = /^\[\[bench/ ? "benches/" : /^\[\[test/ ? "tests/" : "" } \
        dir != "" && /^name/ { path = FILENAME; sub("Cargo.toml", dir, path); print path $2 ".rs" }' \
        crates/*/Cargo.toml | xargs -r -n 1 install -D -m 0644 /dev/null; \
    cargo build --release --locked -p omeka-cli
COPY crates ./crates
# `--locked` refuses a dependency change that Cargo.lock does not record.
#
# The CLI package's binary is installed under the name this image exports, so
# the crate's own binary name never has to match it. The loop holds the product's
# name and the name the crate declares on a tree that predates the rename, and
# installs whichever the build produced. Drop the second name and the loop once
# the rename has landed everywhere.
#
# The loop also refuses a binary whose SQLite lost the flags in .cargo/config.toml:
# it would answer correctly, only slower, so nothing else would show it.
#
# Cargo trusts an artifact newer than its source's mtime, and the crates built empty above
# are newer than a checkout. Touching the copied sources rebuilds the workspace crates.
#
# The target folder goes at the end, so this layer holds the binary alone. It is written to
# the layer cache on every push to main, and what it held changes every time.
#
# CI sets this to 0 to check this file in less time; a published image leaves it empty. It
# names each of our crates, because a level for the whole profile also changes how build
# scripts and macros compile, and then cargo compiles every dependency again.
ARG CRATES_OPT_LEVEL=
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    set -eux; \
    find crates -type f -exec touch {} +; \
    set --; \
    if [ -n "$CRATES_OPT_LEVEL" ]; then \
        for crate in crates/*/; do \
            set -- "$@" --config "profile.release.package.$(basename "$crate").opt-level=$CRATES_OPT_LEVEL"; \
        done; \
    fi; \
    cargo build --release --locked -p omeka-cli "$@"; \
    for bin in target/release/romeka target/release/omeka; do \
        if [ -x "$bin" ]; then \
            grep -aq DEFAULT_MEMSTATUS=0 "$bin" \
                || { echo "SQLite was built without the flags in .cargo/config.toml" >&2; exit 1; }; \
            install -D -m 0755 "$bin" /out/romeka; rm -rf target; exit 0; \
        fi; \
    done; \
    echo "no CLI binary at target/release" >&2; exit 1

# Stage 3: ffmpeg and ffprobe, statically linked.
#
# Debian 12's `ffmpeg` package installs 461 MiB of packages: libavfilter
# depends on Mesa's software GL (112 MiB of LLVM), PulseAudio, SDL, VA-API and
# VDPAU, none of which a still or a duration needs. Building only the native
# codecs against a static dav1d gives both commands in 38 MiB, and it decodes
# the HEIC still Debian 12's 5.1 cannot read (`packaging/README.md` has the
# measurement).
#
# Everything is pinned by URL and sha256. The build reads no network at run
# time (`--disable-network`): a tool opens a file in the store, never a URL.
FROM debian:bookworm-slim AS ffmpeg-build
ARG FFMPEG_VERSION=7.1.5
ARG FFMPEG_SHA256=de668509caf9e35e3cd162473441fdb29538c6d96ed080292b3cf9e6fc5d558f
ARG DAV1D_VERSION=1.5.1
ARG DAV1D_SHA256=401813f1f89fa8fd4295805aa5284d9aed9bc7fc1fdbe554af4292f64cbabe21
ARG X264_COMMIT=b35605ace3ddf7c1a5d67a2eb553f034aef41d55
ARG X264_SHA256=6eeb82934e69fd51e043bd8c5b0d152839638d1ce7aa4eea65a3fedcf83ff224
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl meson nasm ninja-build pkg-config xz-utils zlib1g-dev; \
    rm -rf /var/lib/apt/lists/*
WORKDIR /src
# dav1d is the AV1 decoder AVIF needs. FFmpeg's own AV1 decoder wants the
# sequence header out of band, and an AVIF keeps it in band, so without dav1d a
# frame from an AVIF fails with "No sequence header available".
RUN set -eux; \
    curl -fsSLo dav1d.tar.xz \
        "https://downloads.videolan.org/pub/videolan/dav1d/${DAV1D_VERSION}/dav1d-${DAV1D_VERSION}.tar.xz"; \
    echo "${DAV1D_SHA256}  dav1d.tar.xz" | sha256sum -c -; \
    mkdir dav1d; \
    tar -xJC dav1d --strip-components=1 -f dav1d.tar.xz; \
    meson setup dav1d/build dav1d \
        --buildtype=release --default-library=static --libdir=lib \
        -Denable_tools=false -Denable_tests=false --prefix=/opt/dav1d; \
    ninja -C dav1d/build install
# x264 is the H.264 encoder the playable copies use (`video_mp4_args` in
# crates/omeka-media/src/tool.rs). FFmpeg has no native H.264 encoder, and an
# image without it fails every video copy with "Option not found" (measured on
# 8124, 2026-10-21). x264 is GPL-2.0-or-later, which this GPL-3.0 project may
# link; the stable branch head is pinned by commit and archive hash.
RUN set -eux; \
    curl -fsSLo x264.tar.bz2 \
        "https://code.videolan.org/videolan/x264/-/archive/${X264_COMMIT}/x264-${X264_COMMIT}.tar.bz2"; \
    echo "${X264_SHA256}  x264.tar.bz2" | sha256sum -c -; \
    mkdir x264; \
    tar -xjC x264 --strip-components=1 -f x264.tar.bz2; \
    cd x264; \
    ./configure --prefix=/opt/x264 --enable-static --enable-pic --disable-cli; \
    make -j"$(nproc)"; \
    make install
# `--disable-network` also drops every protocol but a local file and a pipe,
# which is all the tools use. AAC is FFmpeg's own encoder.
RUN set -eux; \
    curl -fsSLo ffmpeg.tar.xz "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VERSION}.tar.xz"; \
    echo "${FFMPEG_SHA256}  ffmpeg.tar.xz" | sha256sum -c -; \
    mkdir ffmpeg; \
    tar -xJC ffmpeg --strip-components=1 -f ffmpeg.tar.xz; \
    cd ffmpeg; \
    PKG_CONFIG_PATH=/opt/dav1d/lib/pkgconfig:/opt/x264/lib/pkgconfig ./configure \
        --prefix=/opt/ffmpeg \
        --disable-autodetect --enable-zlib --enable-libdav1d \
        --enable-gpl --enable-libx264 \
        --disable-doc --disable-debug --disable-shared --enable-static --enable-small \
        --disable-network --enable-protocol=file,pipe; \
    make -j"$(nproc)"; \
    install -D -m 0755 ffmpeg /opt/ffmpeg/bin/ffmpeg; \
    install -D -m 0755 ffprobe /opt/ffmpeg/bin/ffprobe
# The image proves it can make a playable copy: the encoder arguments of
# `video_mp4_args`, on a generated second of picture and tone. A build whose
# ffmpeg lacks an encoder those arguments name fails here, not on a curator's file.
RUN set -eux; \
    /opt/ffmpeg/bin/ffmpeg -hide_banner -loglevel error \
        -f lavfi -i testsrc=duration=1:size=320x240:rate=25 \
        -f lavfi -i sine=duration=1 \
        -map 0:v:0 -map 1:a \
        -vf "scale=w='if(gte(iw,ih),-2,min(iw,1080))':h='if(gte(iw,ih),min(ih,1080),-2)'" \
        -c:v libx264 -preset medium -crf 23 -pix_fmt yuv420p \
        -c:a aac -b:a 128k -movflags +faststart /tmp/selftest.mp4; \
    /opt/ffmpeg/bin/ffprobe -v error -show_entries stream=codec_name -of csv=p=0 /tmp/selftest.mp4 | sort | tr '\n' ' ' | grep -qx 'aac h264 '; \
    rm /tmp/selftest.mp4

# Stage 4: the media tools every image shares. Each command is optional at
# runtime (`crates/omeka-media/src/tool.rs`): an installation that drops one
# skips that derivative with the command's name as the reason, never an error.
#
# `pdftoppm` (poppler-utils) makes a PDF's first page, and `exiftool`
# (libimage-exiftool-perl) extracts the full-size JPEG a camera RAW file embeds,
# so a NEF gets a JPEG access master without decoding its sensor data. Both are
# small enough for every deployment (measured 2026-10-21, `packaging/README.md`).
FROM debian:bookworm-slim AS media-base
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
        ca-certificates \
        libimage-exiftool-perl \
        poppler-utils; \
    rm -rf /var/lib/apt/lists/*; \
    groupadd --system romeka; \
    useradd --system --gid romeka --home-dir /data --shell /usr/sbin/nologin romeka; \
    mkdir -p /db /data/files; \
    chown -R romeka:romeka /db /data
COPY --from=ffmpeg-build /opt/ffmpeg /opt/ffmpeg
# `ffmpeg` makes a video's poster and decodes AVIF and HEIC, and its `ffprobe`
# reads the duration and frame size a time-based IIIF canvas needs.
ENV PATH=/opt/ffmpeg/bin:$PATH

# Stage 5: the separate tools image the job runner calls, for the formats the
# main image leaves out. It is the same worker binary with every access-copy
# command installed:
#
#     docker build -f packaging/Dockerfile --target media-tools -t romeka-s:media-tools .
#     docker run --rm -v romeka_db:/db -v romeka_files:/data/files \
#         romeka-s:media-tools media derivatives --database /db/romeka.db --store /data/files
#
# `vips` (`libvips-tools`, with its TIFF, HEIC, PSD and EXR loaders) makes the
# JPEG access master for a layout the image crate refuses, `dcraw_emu`
# (`libraw-bin`) decodes a RAW with no embedded preview, and `gs`
# (`ghostscript`) rasterises page one of an EPS, AI or PS file. Measured, that
# set adds 232 MB, which is why it is a second image rather than every
# deployment's (see `packaging/README.md`).
FROM media-base AS media-tools
# The access-copy commands this image adds, as one list so a new one is measured
# before it is taken (`packaging/README.md`, "The media tools"). Building with an
# empty or shorter list is how each command's size was measured
# (`.evidence/tool-sizes.sh` in the unit that added them):
#
#     docker build -f packaging/Dockerfile --target media-tools \
#         --build-arg MEDIA_TOOLS_EXTRA=libvips-tools -t romeka-s:measure-vips .
ARG MEDIA_TOOLS_EXTRA="ghostscript libraw-bin libvips-tools"
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
        ${MEDIA_TOOLS_EXTRA}; \
    rm -rf /var/lib/apt/lists/*
COPY --from=build /out/romeka /usr/local/bin/romeka
WORKDIR /data
USER romeka
ENTRYPOINT ["/usr/local/bin/romeka"]

# Stage 6: the office document tools. LibreOffice turns a document into the PDF
# access copy a reader and a canvas need, and it is deliberately not part of the
# runtime image: measured 2026-10-21, the three `-nogui` packages and their fonts
# add 401 MB, where the whole runtime image is 343 MB. An install that wants the
# copies runs the same job runner from this image against the server's database
# and store:
#
#     docker build -f packaging/Dockerfile --target office-tools -t romeka-s:office-tools .
#     docker run --rm -v romeka_db:/db -v romeka_files:/data/files \
#         romeka-s:office-tools media derivatives --database /db/romeka.db --store /data/files
#
# `--retry` puts back the rows a server without LibreOffice settled with
# `needs soffice, not installed`. The `-nogui` packages are LibreOffice's
# headless builds, and there is no X server in this image. DejaVu and Liberation
# are the fonts a document names; without them a PDF substitutes a different
# face and its line breaks move.
FROM media-tools AS office-tools
# The tools image runs as `romeka`; the package install needs root, and the image
# goes back to the job runner's user for the copies it writes.
USER root
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
        libreoffice-writer-nogui \
        libreoffice-calc-nogui \
        libreoffice-impress-nogui \
        fonts-dejavu \
        fonts-liberation; \
    rm -rf /var/lib/apt/lists/*
USER romeka

# Stage 7: Caddy with its low-port capability set. The capability is an xattr
# on the binary and the runtime's COPY preserves it, so the 52 MiB binary is
# copied into the image once. Setting it in the runtime would copy the file up
# into a second layer of the same size.
#
# The official Caddy image is an Alpine build, and its binary is static, so it
# runs unchanged on the runtime's glibc base, which is what the Rust stage links
# against (glibc, not musl).
FROM caddy:2.11-alpine AS caddy
RUN apk add --no-cache libcap \
    && setcap cap_net_bind_service=+ep /usr/bin/caddy

# Stage 8: the runtime. It starts from the base tools stage, so the tool list
# and their provenance above is the only place either is written down.
FROM media-base AS runtime
COPY --from=caddy /usr/bin/caddy /usr/local/bin/caddy
# Caddy terminates TLS on :80 and :443 and the container runs as a non-root
# user, so the low-port capability is attached to the binary. A container that
# runs non-root gets no capability from `cap_add`, and the capability on the
# file is what lets a non-root process bind a privileged port.
#
# `media-types` installs /etc/mime.types, which Go's mime package reads at the
# first lookup. It is the floor under the server's stored type: a file with no
# row type still gets a correct Content-Type for .mov, .mkv, .ogv, .glb, .avif
# and the like, where the bare image had an empty table. `bash` is what the
# entrypoint needs (`wait -n`, arrays, `set -o pipefail`), and `curl` is what
# the health check and an operator's debugging reach for. `libcap2-bin` is
# `getcap`, which is how the capability on Caddy is read back from a running
# image.
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
        bash curl libcap2-bin media-types; \
    rm -rf /var/lib/apt/lists/*; \
    mkdir -p /srv/dist /srv/caddy/data /srv/caddy/config /archive; \
    chown -R romeka:romeka /db /data /srv

COPY --from=build /out/romeka /usr/local/bin/romeka
COPY --from=web /web/dist /srv/dist
# The image carries the origin config so a plain `docker run` works; compose
# mounts the same file from deploy/ so an operator edit needs a restart.
COPY deploy/Caddyfile /etc/caddy/Caddyfile
COPY --chmod=0755 packaging/entrypoint.sh /usr/local/bin/romeka-entrypoint
COPY --chmod=0755 packaging/keep-bundle.sh /usr/local/bin/romeka-keep-bundle

# ROMEKA_DB and ROMEKA_STORE are the deployment's, not the server's: compose
# mounts a volume at each path. ROMEKA_API_HOST and ROMEKA_API_PORT are the
# server's own variable names, and the entrypoint passes them on the command
# line, which wins over the environment, so the two agree by construction.
ENV ROMEKA_DB=/db/romeka.db \
    ROMEKA_STORE=/data/files \
    ROMEKA_DIST=/srv/dist \
    ROMEKA_CADDYFILE=/etc/caddy/Caddyfile \
    ROMEKA_API_HOST=127.0.0.1 \
    ROMEKA_API_PORT=8123 \
    XDG_DATA_HOME=/srv/caddy/data \
    XDG_CONFIG_HOME=/srv/caddy/config

# ROMEKA_ARCHIVE_ROOT is unset, so the archive import is off. To turn it on,
# mount a folder read-only at /archive and set ROMEKA_ARCHIVE_ROOT=/archive
# (deploy/compose.archive.yaml does both).

# The store root the server resolves is `files` under its working directory
# (`crates/omeka-server/src/lib.rs`, FILES_ROOT), so the process starts in the
# store's parent and the volume mount agrees with the path it serves.
WORKDIR /data

# The origin listens on 80 and 443 and the server on loopback, so only the two
# public ports leave the container.
EXPOSE 80 443

USER romeka

# Liveness: the server answers. It goes to the server directly rather than
# through Caddy, so an origin that is still waiting for a certificate cannot
# make a healthy server look dead. compose reads this same check.
HEALTHCHECK --interval=30s --timeout=5s --start-period=60s --retries=3 \
    CMD curl -fsS "http://${ROMEKA_API_HOST}:${ROMEKA_API_PORT}/health" || exit 1

ENTRYPOINT ["/usr/local/bin/romeka-entrypoint"]
