#!/usr/bin/env bash
# 部署本仓库的 respan-gateway 到本机 systemd 实例。
#
# 用法：
#   apps/deploy.sh                    构建 UI + gateway，发新 release 并切换重启
#   apps/deploy.sh --restart          不构建，用 current 指向的产物重挂并重启
#   apps/deploy.sh --rollback [目录]  切回某个旧 release（默认上一个）
#
# 布局沿用现状：/opt/respan-gateway/releases/<tag>/respan-gateway，
# /opt/respan-gateway/current -> releases/<tag>，systemd 单元 respan-gateway。
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
opt=/opt/respan-gateway
current="$opt/current"
releases="$opt/releases"
service=respan-gateway

healthcheck() {
    local port
    port=$(grep -oP 'listen\s*=\s*"\K[^"]+' /etc/respan-gateway/gateway.toml | cut -d: -f2)
    for _ in 1 2 3 4 5; do
        [[ $(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${port:-8080}/healthz" 2>/dev/null) == 200 ]] && {
            echo "deployed: $1 (healthz ok on :${port:-8080})"
            return 0
        }
        sleep 1
    done
    echo "service active but healthz not answering; check: journalctl -u $service" >&2
    return 1
}

switch_restart() { # $1 = release 目录名
    ln -sfn "$releases/$1" "$current"
    systemctl restart "$service"
    sleep 1
    if ! systemctl is-active --quiet "$service"; then
        echo "service failed to start; check: journalctl -u $service" >&2
        return 1
    fi
    healthcheck "$1"
}

mode=${1:-deploy}

case $mode in
--rollback)
    [[ $(id -u) -eq 0 ]] || exec sudo "$0" "$@"
    running=$(basename "$(readlink "$current")")
    previous=$(ls -1t "$releases" | grep -vx "$running" | head -1)
    target=${2:-$previous}
    [[ -n $target && -d $releases/$target ]] || { echo "no such release: ${target:-<none>}" >&2; exit 1; }
    switch_restart "$target"
    ;;

--restart)
    [[ $(id -u) -eq 0 ]] || exec sudo "$0" "$@"
    switch_restart "$(basename "$(readlink "$current")")"
    ;;

--install) # 内部阶段：以 root 安装已构建好的二进制并切换
    [[ ${2:-} =~ ^[A-Za-z0-9._-]+$ ]] || { echo "bad tag" >&2; exit 1; }
    dir="$releases/$2"
    mkdir -p "$dir"
    install -m 755 "$repo/target/release/respan-gateway" "$dir/respan-gateway"
    echo "release: $dir"
    switch_restart "$2"
    ;;

*)
    # 构建：UI 先行（build.rs 把它嵌进二进制），再编译 gateway。
    cd "$repo"
    echo "== build ui"
    (cd apps/ui && pnpm install --frozen-lockfile && pnpm build)
    echo "== build gateway"
    cargo build --release -p respan-gateway
    [[ -x target/release/respan-gateway ]] || { echo "build produced no binary" >&2; exit 1; }

    # 版本目录名：分支短名 + 短 SHA；工作区脏则加 .dirty。
    tag="$(git rev-parse --abbrev-ref HEAD | tr '/_' '--')-$(git rev-parse --short HEAD)"
    git diff --quiet || tag="$tag.dirty"
    exec sudo "$0" --install "$tag"
    ;;
esac
