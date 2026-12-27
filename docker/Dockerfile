# syntax=docker/dockerfile:1.7
# aicortex on its chassis (spec 043 B-1, B-2): one container with the
# `aicortex` binary and rauthy, one volume, one port.
#
#   docker build -f docker/Dockerfile -t aicortex .
#
# The second variant carries the files of a local embedding model, for an
# installation without a network. The builder names the model and supplies its
# two files in a directory; the build checks them against the digests given and
# fetches nothing:
#
#   docker build -f docker/Dockerfile -t aicortex:weights \
#     --build-arg WEIGHTS=embedded --build-context model=/path/to/the/model \
#     --build-arg MODEL=<name> --build-arg MODEL_DIMS=<width> \
#     --build-arg WEIGHTS_URL=<https address> --build-arg WEIGHTS_SHA256=<digest> \
#     --build-arg VOCABULARY_URL=<https address> --build-arg VOCABULARY_SHA256=<digest> .

# Everything structural is the chassis's: the user, the volume, the port, the
# entry point, and rauthy, which its build pins by digest and checks by hash.
# This is the runtime image of the rahi version in Cargo.lock; a rahi upgrade
# moves both (apps/aicortex/tests/packaging.rs holds them together). The digest
# is that of the multi-architecture index, and rahi signs its provenance:
#
#   gh attestation verify --repo statecrafting/rahi oci://<this reference>
ARG RAHI_RUNTIME=ghcr.io/statecrafting/rahi-runtime:0.13.0@sha256:53fcf9827affe724ae934633210662c9add52de84aef06714b9f9a887fba7f91
# The compiler rust-toolchain.toml pins, on the Debian release of the runtime.
ARG RUST_IMAGE=rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d
# `none` or `embedded`.
ARG WEIGHTS=none

FROM ${RUST_IMAGE} AS build
# The image has the pinned compiler; without this, rustup would fetch the
# components that only development needs.
ENV RUSTUP_TOOLCHAIN=1.100.1
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=aicortex-target,target=/src/target,sharing=locked \
    cargo build --release --locked -p aicortex \
    && install -D -m 0755 target/release/aicortex /out/aicortex

FROM ${RAHI_RUNTIME} AS cell
USER root
# The chassis's entry point runs `rahi`, whatever the cell is called. The
# second name is the one the documentation uses.
COPY --from=build /out/aicortex /usr/local/bin/rahi
RUN ln -s rahi /usr/local/bin/aicortex
USER rahi

# The default: no model is named. A deployment that names one puts its files on
# the volume, or allows `serve` to fetch them there (015 B-5).
FROM cell AS weights-none
ENV AICORTEX_EMBED_MODELS_DIR=/data/models
LABEL ing.statecraft.aicortex.weights="none"

# Empty unless the builder passes `--build-context model=<directory>`, which
# takes its place.
FROM scratch AS model

FROM cell AS weights-embedded
ARG MODEL
ARG MODEL_DIMS
ARG MODEL_NORMALIZED=true
ARG WEIGHTS_FILE=model.safetensors
ARG WEIGHTS_URL
ARG WEIGHTS_SHA256
# The tokenizer, which is the model's vocabulary.
ARG VOCABULARY_FILE=tokenizer.json
ARG VOCABULARY_URL
ARG VOCABULARY_SHA256
USER root
COPY --from=model ${WEIGHTS_FILE} ${VOCABULARY_FILE} /usr/local/share/aicortex/models/
RUN set -eu; \
    : "${MODEL:?}" "${MODEL_DIMS:?}" "${WEIGHTS_URL:?}" "${VOCABULARY_URL:?}"; \
    cd /usr/local/share/aicortex/models; \
    chmod 0755 . && chmod 0444 "${WEIGHTS_FILE}" "${VOCABULARY_FILE}"; \
    echo "${WEIGHTS_SHA256:?}  ${WEIGHTS_FILE}" | sha256sum -c -; \
    echo "${VOCABULARY_SHA256:?}  ${VOCABULARY_FILE}" | sha256sum -c -
USER rahi
ENV AICORTEX_EMBED_PROVIDER=local \
    AICORTEX_EMBED_MODELS_DIR=/usr/local/share/aicortex/models \
    AICORTEX_EMBED_MODEL=${MODEL} \
    AICORTEX_EMBED_DIMS=${MODEL_DIMS} \
    AICORTEX_EMBED_NORMALIZED=${MODEL_NORMALIZED} \
    AICORTEX_EMBED_WEIGHTS_FILE=${WEIGHTS_FILE} \
    AICORTEX_EMBED_WEIGHTS_URL=${WEIGHTS_URL} \
    AICORTEX_EMBED_WEIGHTS_SHA256=${WEIGHTS_SHA256} \
    AICORTEX_EMBED_TOKENIZER_FILE=${VOCABULARY_FILE} \
    AICORTEX_EMBED_TOKENIZER_URL=${VOCABULARY_URL} \
    AICORTEX_EMBED_TOKENIZER_SHA256=${VOCABULARY_SHA256}
LABEL ing.statecraft.aicortex.weights="embedded" \
      ing.statecraft.aicortex.model="${MODEL}"

FROM weights-${WEIGHTS} AS runtime
