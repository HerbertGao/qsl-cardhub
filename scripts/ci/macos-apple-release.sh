#!/usr/bin/env bash
# macOS 发版：校验凭据、导入 Developer ID 证书、DMG 公证订书、验证产物（供 release.yml 调用）
# 不得在此脚本或日志中打印任何 secret 明文。

set -euo pipefail

# cmd_import_cert 写入的临时 .p12；须在函数外可见，供 EXIT trap 在 set -u 下安全清理
TMP_P12=""

usage() {
  echo "用法: $0 <validate|import-cert|write-api-key|sign-pdfium-dylibs|notarize-staple-dmg|verify-artifacts> [参数...]" >&2
  exit 2
}

notarize_has_apple_id() {
  [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_PASSWORD:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ]
}

notarize_has_api() {
  [ -n "${APPLE_API_ISSUER:-}" ] && [ -n "${APPLE_API_KEY:-}" ] && [ -n "${APPLE_API_KEY_BASE64:-}" ]
}

apple_id_partial() {
  local any=false all=true
  [ -n "${APPLE_ID:-}" ] && any=true || all=false
  [ -n "${APPLE_PASSWORD:-}" ] && any=true || all=false
  [ -n "${APPLE_TEAM_ID:-}" ] && any=true || all=false
  $any && ! $all
}

api_partial() {
  local any=false all=true
  [ -n "${APPLE_API_ISSUER:-}" ] && any=true || all=false
  [ -n "${APPLE_API_KEY:-}" ] && any=true || all=false
  [ -n "${APPLE_API_KEY_BASE64:-}" ] && any=true || all=false
  $any && ! $all
}

unlock_build_keychain() {
  : "${KEYCHAIN_PASSWORD:?}"
  security default-keychain -s build.keychain
  security list-keychains -d user -s build.keychain
  security unlock-keychain -p "$KEYCHAIN_PASSWORD" build.keychain
}

run_notarytool_submit() {
  local artifact="$1"
  shift
  local -a args=(submit "$artifact" --wait)
  if notarize_has_api && [ -n "${APPLE_API_KEY_PATH:-}" ]; then
    xcrun notarytool "${args[@]}" \
      --key "$APPLE_API_KEY_PATH" \
      --key-id "$APPLE_API_KEY" \
      --issuer "$APPLE_API_ISSUER"
  elif notarize_has_apple_id; then
    xcrun notarytool "${args[@]}" \
      --apple-id "$APPLE_ID" \
      --password "$APPLE_PASSWORD" \
      --team-id "$APPLE_TEAM_ID"
  else
    echo "::error::公证凭据未配置完整，无法提交 notarytool。" >&2
    exit 1
  fi
}

cmd_validate() {
  local missing=()
  [ -z "${APPLE_CERTIFICATE:-}" ] && missing+=("APPLE_CERTIFICATE")
  [ -z "${APPLE_CERTIFICATE_PASSWORD:-}" ] && missing+=("APPLE_CERTIFICATE_PASSWORD")
  [ -z "${KEYCHAIN_PASSWORD:-}" ] && missing+=("KEYCHAIN_PASSWORD")

  if apple_id_partial; then
    missing+=("APPLE_ID / APPLE_PASSWORD / APPLE_TEAM_ID 须三者齐全，或全部留空")
  fi
  if api_partial; then
    missing+=("APPLE_API_ISSUER / APPLE_API_KEY / APPLE_API_KEY_BASE64 须三者齐全，或全部留空")
  fi

  local has_apple_id=false
  local has_api=false
  if notarize_has_apple_id; then
    has_apple_id=true
  fi
  if notarize_has_api; then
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

  if [ -n "${GITHUB_ENV:-}" ]; then
    if [ "$has_api" = true ]; then
      echo "MACOS_NOTARIZE_VIA=api" >>"$GITHUB_ENV"
    else
      echo "MACOS_NOTARIZE_VIA=apple-id" >>"$GITHUB_ENV"
    fi
  fi

  echo "macOS 发版 Apple 凭据检查通过（未输出 secret 内容）。"
}

cmd_import_cert() {
  : "${APPLE_CERTIFICATE:?}"
  : "${APPLE_CERTIFICATE_PASSWORD:?}"
  : "${KEYCHAIN_PASSWORD:?}"

  TMP_P12="${RUNNER_TEMP:?}/apple-signing-certificate.p12"
  trap 'rm -f "${TMP_P12:-}"' EXIT

  echo "$APPLE_CERTIFICATE" | base64 --decode >"$TMP_P12"

  security create-keychain -p "$KEYCHAIN_PASSWORD" build.keychain
  security default-keychain -s build.keychain
  unlock_build_keychain
  # 发版作业含编译与公证，禁用超时自动上锁（默认 3600s 会导致构建后 DMG 签名找不到私钥）。
  # 勿使用 set-keychain-settings -t 0：在 CI 上会触发 SecKeychainSetSettings 交互授权并永久挂起。
  security set-keychain-settings build.keychain
  security import "$TMP_P12" -k build.keychain -f pkcs12 -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign -T /usr/bin/security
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
  if ! notarize_has_api; then
    return 0
  fi
  local key_path
  key_path="${RUNNER_TEMP:?}/AuthKey_${APPLE_API_KEY}.p8"
  echo "$APPLE_API_KEY_BASE64" | base64 --decode >"$key_path"
  chmod 600 "$key_path"
  echo "APPLE_API_KEY_PATH=$key_path" >>"${GITHUB_ENV:?}"
  echo "已写入 App Store Connect API 密钥文件路径（非 secret）。"
}

# tauri.conf.json 将 pdfium 打入 Contents/Resources；Tauri bundler 不会对其中的 dylib 做 Developer ID 签名。
# 两个架构的 libpdfium 均会打进每个 macOS 包，发版前须在本地对两者签名（不提交已签名的文件）。
cmd_sign_pdfium_dylibs() {
  : "${APPLE_SIGNING_IDENTITY:?}"

  unlock_build_keychain

  local -a dylibs=(
    resources/pdfium/macos-arm64/libpdfium.dylib
    resources/pdfium/macos-x64/libpdfium.dylib
  )

  for dylib in "${dylibs[@]}"; do
    if [ ! -f "$dylib" ]; then
      echo "::error::未找到 pdfium 库: $dylib" >&2
      exit 1
    fi
    echo "对 pdfium dylib 签名: $dylib"
    codesign --force --timestamp --sign "$APPLE_SIGNING_IDENTITY" "$dylib"
    codesign --verify --verbose=2 "$dylib"
  done

  echo "pdfium dylib Developer ID 签名与校验完成。"
}

cmd_notarize_staple_dmg() {
  local dmg_path="$1"
  : "${APPLE_SIGNING_IDENTITY:?}"

  unlock_build_keychain

  if [ ! -f "$dmg_path" ]; then
    echo "::error::未找到 DMG: $dmg_path" >&2
    exit 1
  fi

  echo "对 DMG 重新签名（Developer ID）: $dmg_path"
  codesign --force --sign "$APPLE_SIGNING_IDENTITY" --timestamp "$dmg_path"

  echo "向 Apple 提交 DMG 公证并等待结果"
  run_notarytool_submit "$dmg_path"

  echo "将公证票据 staple 到 DMG"
  xcrun stapler staple "$dmg_path"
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
    sign-pdfium-dylibs) cmd_sign_pdfium_dylibs ;;
    notarize-staple-dmg)
      [ $# -eq 2 ] || usage
      cmd_notarize_staple_dmg "$2"
      ;;
    verify-artifacts)
      [ $# -eq 3 ] || usage
      cmd_verify_artifacts "$2" "$3"
      ;;
    *) usage ;;
  esac
}

main "$@"