#!/usr/bin/env bash
# Installs the pinned LunarG Vulkan SDK on a Linux runner, as vulkan-sdk.ps1 does on Windows. The shader compiler of Ubuntu 24.04 is too
# old: ggml's Vulkan build then leaves out the faster shaders for many cards, without an error.
set -euo pipefail

version=1.4.363.1
sha256=b7867d8ca658563813af666f34b93db87f1b1c7d9d69d97e924c210c7ba33eb8
archive=$RUNNER_TEMP/vulkansdk.tar.xz

curl -fsSL --retry 3 -o "$archive" "https://sdk.lunarg.com/sdk/download/$version/linux/vulkansdk-linux-x86_64-$version.tar.xz"
echo "$sha256  $archive" | sha256sum --check
tar -xJf "$archive" -C "$RUNNER_TEMP"
rm "$archive"

sdk=$RUNNER_TEMP/$version/x86_64
"$sdk/bin/glslc" --version
echo "VULKAN_SDK=$sdk" >> "$GITHUB_ENV"
echo "$sdk/bin" >> "$GITHUB_PATH"
