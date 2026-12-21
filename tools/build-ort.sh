#!/usr/bin/env zsh
# Builds ONNX Runtime as one static archive, from its sources and with nothing else at hand: CMake fetches
# what it links, at the versions and hashes of its own `cmake/deps.txt`.
# usage: build-ort.sh <android|mac> <Release|MinSizeRel> [jobs]
# `tools/ort-operators.config` lists the kernels the model needs, and the others are left out. A model with
# a new operator needs a new list, from ONNX Runtime's `create_reduced_build_config.py`.
set -eu
platform=$1; config=$2; jobs=${3:-6}
version=1.32.0
commit=fab30a46491a40f5e4c968b80e8a59acbbb91b53
root=${0:A:h:h}
infer=$root/data/raw/ort
src=$infer/ortsrc
. $root/tools/android-env.sh
min_sdk=$(android_setting minSdk)
ndk=$(android_ndk)
ar=$(android_ndk_bin)/llvm-ar
build=$infer/ortbuild/${version}_${platform}_$config
dist=$infer/$platform
mkdir -p $build $dist
[[ -d $src ]] || git clone -q -c advice.detachedHead=false --depth 1 --branch v$version https://github.com/microsoft/onnxruntime $src
[[ $(git -C $src rev-parse HEAD) == $commit ]] || { echo "$src is not ONNX Runtime $version."; exit 1; }

# Its configure step and generators are in Python, and one of them imports `onnx`.
python=$infer/venv/bin/python
[[ -x $python ]] || { uv venv -q $infer/venv && uv pip install -q --python $python onnx==1.24.0 flatbuffers==26.12.11; }
(cd $src/tools/ci_build && $python reduce_op_kernels.py $root/tools/ort-operators.config \
  --cmake_build_dir $build --is_extended_minimal_build_or_higher)

prefix_map="-ffile-prefix-map=$infer=ort -ffile-prefix-map=$HOME=~"
# Return-address signing and branch targets. Hints on older cores, and the NDK runtime carries them too.
[[ $platform == android ]] && prefix_map+=" -mbranch-protection=standard"
common=(
  -Wno-dev -G Ninja -DCMAKE_BUILD_TYPE=$config -DPython_EXECUTABLE=$python -DPython3_EXECUTABLE=$python
  # A package installed on this machine must not stand in for a pinned one.
  -DFETCHCONTENT_TRY_FIND_PACKAGE_MODE=NEVER -DFETCHCONTENT_QUIET=ON
  -Donnxruntime_USE_TELEMETRY=OFF -Donnxruntime_USE_MIMALLOC=OFF -Donnxruntime_ENABLE_PYTHON=OFF
  -Donnxruntime_BUILD_SHARED_LIB=OFF -Donnxruntime_BUILD_UNIT_TESTS=OFF -Donnxruntime_BUILD_BENCHMARKS=OFF
  -Donnxruntime_DISABLE_ML_OPS=ON -Donnxruntime_DISABLE_RTTI=ON -Donnxruntime_DISABLE_EXCEPTIONS=ON
  -Donnxruntime_MINIMAL_BUILD=ON -Donnxruntime_EXTENDED_MINIMAL_BUILD=ON -Donnxruntime_MINIMAL_BUILD_CUSTOM_OPS=OFF
  -Donnxruntime_REDUCED_OPS_BUILD=ON -DONNX_MINIMAL_BUILD=ON -Donnxruntime_USE_VCPKG=OFF
  -Donnxruntime_DISABLE_FLOAT8_TYPES=ON -Donnxruntime_DISABLE_FLOAT4_TYPES=ON
  -Donnxruntime_DEV_MODE=OFF
  # `__FILE__` lands in the strings of the library, and tools/check-release.sh refuses a machine path.
  "-DCMAKE_C_FLAGS=$prefix_map" "-DCMAKE_ASM_FLAGS=$prefix_map"
)
if [[ $platform == android ]]; then
  plat=(
    -DCMAKE_TOOLCHAIN_FILE=$ndk/build/cmake/android.toolchain.cmake -DANDROID_ABI=arm64-v8a
    -DANDROID_PLATFORM=android-$min_sdk -DANDROID_MIN_SDK=$min_sdk -DANDROID_STL=c++_static
    -DANDROID_USE_LEGACY_TOOLCHAIN_FILE=false -Donnxruntime_USE_SVE=ON -Donnxruntime_USE_KLEIDIAI=OFF
    "-DCMAKE_CXX_FLAGS=-Wno-error=unused-const-variable $prefix_map"
  )
else
  # KleidiAI trips a -Werror on this host. The host build proves loading and bytes, not Android kernels.
  plat=(-DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_OSX_DEPLOYMENT_TARGET=14.0 -Donnxruntime_USE_KLEIDIAI=OFF
    "-DCMAKE_CXX_FLAGS=$prefix_map")
fi

cd $build
[[ -f build.ninja ]] || cmake $src/cmake $common $plat
nice -n 10 ninja -j $jobs onnxruntime_session onnxruntime_providers onnxruntime_optimizer onnxruntime_framework \
  onnxruntime_graph onnxruntime_util onnxruntime_common onnxruntime_mlas onnxruntime_flatbuffers onnxruntime_lora \
  onnx onnx_proto cpuinfo

# ort-sys takes a single libonnxruntime.a when present (static_link/mod.rs), so merge everything built.
libs=(libonnxruntime_session.a libonnxruntime_optimizer.a libonnxruntime_providers.a libonnxruntime_framework.a
      libonnxruntime_graph.a libonnxruntime_util.a libonnxruntime_common.a libonnxruntime_mlas.a
      libonnxruntime_flatbuffers.a libonnxruntime_lora.a)
libs+=(_deps/**/*.a(.N))
{
  echo "create $dist/libonnxruntime.a"
  for l in $libs; do case $l in *gtest*|*gmock*|*libre2*|*libprotobuf.a|*protoc*) ;; *) echo "addlib $l";; esac; done
  echo save; echo end
} > $build/merge.mri
rm -f $dist/libonnxruntime.a
$ar -M < $build/merge.mri
cp $build/merge.mri $dist/
ls -la $dist/libonnxruntime.a
