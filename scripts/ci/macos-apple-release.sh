#!/usr/bin/env bash
# macOS 发版：校验凭据、导入 Developer ID 证书、验证签名与公证订书（供 release.yml 调用）
# 不得在此脚本或日志中打印任何 secret 明文。

set -euo pipefail

usage() {
  echo "用法: $0 <validate|import-cert|write-api-key|verify-artifacts> [参数...]" >&2
  exit 2
}

cmd_validate() {
  local missing=()
  [ -z "${APPLE_CERTIFICATE:-}" ] && missing+=("APPLE_CERTIFICATE")
  [ -z "${APPLE_CERTIFICATE_PASSWORD:-}" ] && missing+=("APPLE_CERTIFICATE_PASSWORD")
  [ -z "${KEYCHAIN_PASSWORD:-}" ] && missing+=("KEYCHAIN_PASSWORD")

  local has_apple_id=false
  local has_api=false
  if [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_PASSWORD:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ]; then
    has_apple_id=true
  fi
  if [ -n "${APPLE_API_ISSUER:-}" ] && [ -n "${APPLE_API_KEY:-}" ] && [ -n "${APPLE_API_KEY_BASE64:-}" ]; then
    has_api=true
  fi
  if [ "$has_apple_id" = false ] && [ "$has_api" = false ]; then
    missing+=(
      "公证：需配置 APPLE_ID+APPLE_PASSWORD+APPLE_TEAM_ID，或 APPLE_API_ISSUER+APPLE_API_KEY+APPLE_API_KEY_BASE64"
    )
  fi

  if [ "${#missing[@]}" -gt 0 ]; then
    echo "::error::macOS 发版缺少必需的 Apple 仓库 secret，已中止（不会上传未签名或未公证的 macOS 包）。"
    for name in "${missing[@]}"; do
      echo "::error::  - ${name}"
    done
    exit 1
  fi

  echo "macOS 发版 Apple 凭据检查通过（未输出 secret 内容）。"
}

cmd_import_cert() {
  : "${APPLE_CERTIFICATE:?}"
  : "${APPLE_CERTIFICATE_PASSWORD:?}"
  : "${KEYCHAIN_PASSWORD:?}"

  local p12
  p12="${RUNNER_TEMP:?}/apple-signing-certificate.p12"
  trap 'rm -f "$p12"' EXIT

  echo "$APPLE_CERTIFICATE" | base64 --decode >"$p12"

  security create-keychain -p "$KEYCHAIN_PASSWORD" build.keychain
  security default-keychain -s build.keychain
  security unlock-keychain -p "$KEYCHAIN_PASSWORD" build.keychain
  security set-keychain-settings -t 3600 -u build.keychain
  security import "$p12" -k build.keychain -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign -T /usr/bin/security
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$KEYCHAIN_PASSWORD" build.keychain

  local cert_id
  cert_id="$(security find-identity -v -p codesigning build.keychain | grep 'Developer ID Application' | head -n 1 | sed -E 's/.*\"([^\"]+)\".*/\1/')"
  if [ -z "$cert_id" ]; then
    echo "::error::导入的证书中未找到 Developer ID Application 签名身份。" >&2
    exit 1
  fi

  echo "APPLE_SIGNING_IDENTITY=$cert_id" >>"${GITHUB_ENV:?}"
  echo "已从临时钥匙串加载签名身份（身份名称已写入 GITHUB_ENV，非 secret）。"
  security find-identity -v -p codesigning build.keychain | grep 'Developer ID Application' || true
}

cmd_write_api_key() {
  if [ -z "${APPLE_API_KEY_BASE64:-}" ]; then
    return 0
  fi
  : "${APPLE_API_KEY:?}"
  local key_path
  key_path="${RUNNER_TEMP:?}/AuthKey_${APPLE_API_KEY}.p8"
  echo "$APPLE_API_KEY_BASE64" | base64 --decode >"$key_path"
  chmod 600 "$key_path"
  echo "APPLE_API_KEY_PATH=$key_path" >>"${GITHUB_ENV:?}"
  echo "已写入 App Store Connect API 密钥文件路径（非 secret）。"
}

cmd_verify_artifacts() {
  local bundle_path="$1"
  local dmg_path="$2"

  if [ ! -f "$dmg_path" ]; then
    echo "::error::未找到 DMG: $dmg_path" >&2
    exit 1
  fi

  local app_path
  app_path="$(find "$bundle_path/macos" -maxdepth 1 -name '*.app' -type d | head -n 1)"
  if [ -z "$app_path" ] || [ ! -d "$app_path" ]; then
    echo "::error::未在 bundle 中找到 .app: $bundle_path/macos" >&2
    exit 1
  fi

  echo "验证 .app 代码签名: $app_path"
  codesign --verify --deep --strict --verbose=2 "$app_path"

  echo "验证 DMG 代码签名与公证订书: $dmg_path"
  codesign --verify --verbose=2 "$dmg_path"
  xcrun stapler validate "$dmg_path"
  spctl -a -vv -t install "$dmg_path" || {
    echo "::error::Gatekeeper 评估未通过，DMG 可能未正确公证或订书。" >&2
    exit 1
  }

  echo "macOS 签名与公证验证通过。"
}

main() {
  [ $# -ge 1 ] || usage
  case "$1" in
    validate) cmd_validate ;;
    import-cert) cmd_import_cert ;;
    write-api-key) cmd_write_api_key ;;
    verify-artifacts)
      [ $# -eq 3 ] || usage
      cmd_verify_artifacts "$2" "$3"
      ;;
    *) usage ;;
  esac
}

main "$@"