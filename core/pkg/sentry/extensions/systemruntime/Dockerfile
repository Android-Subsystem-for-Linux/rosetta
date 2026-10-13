FROM arm64v8/ubuntu:22.04@sha256:a0c17bf45e5df8a1434cc5501c157fa175def4b86b6db39d97182a403e43d97c

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential cmake ninja-build python3 git ca-certificates \
    && rm -rf /var/lib/apt/lists/*
