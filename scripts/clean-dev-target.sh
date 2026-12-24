#!/bin/sh
set -eu

limit_kib=$((12 * 1024 * 1024))

if [ "$#" -ne 1 ]; then
  echo "用法: clean-dev-target.sh <repository-root>" >&2
  exit 2
fi

root_dir=$1
case "$root_dir" in
  /*) ;;
  *)
    echo "拒绝清理：仓库根目录必须是绝对路径" >&2
    exit 2
    ;;
esac

if [ ! -f "$root_dir/Cargo.toml" ]; then
  echo "拒绝清理：指定目录不是 Cargo 仓库根目录" >&2
  exit 2
fi

target_dir="$root_dir/target"
if [ -L "$target_dir" ]; then
  echo "拒绝清理：target 不能是符号链接" >&2
  exit 2
fi
if [ ! -d "$target_dir" ]; then
  exit 0
fi

target_kib=$(du -sk "$target_dir" | awk 'NR == 1 { print $1 }')
case "$target_kib" in
  ''|*[!0-9]*)
    echo "拒绝清理：无法确认 target 目录大小" >&2
    exit 2
    ;;
esac

if [ "$target_kib" -le "$limit_kib" ]; then
  exit 0
fi

echo "target 超过 12 GiB，正在自动清理可再生成的 Rust 构建缓存..."
cd "$root_dir"
if ! cargo clean --target-dir "$target_dir"; then
  echo "自动清理失败，已停止开发客户端启动" >&2
  exit 1
fi
echo "Rust 构建缓存清理完成，接下来将执行完整重编译。"
