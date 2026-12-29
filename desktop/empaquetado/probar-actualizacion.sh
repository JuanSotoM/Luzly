#!/bin/bash
# Prueba una actualización completa en este sistema: instala esta versión, publica una 99.0.0 en
# un servidor local y comprueba que el programa instalado se cambia y se reabre solo.
#
#   empaquetado/probar-actualizacion.sh
#
# macOS y Linux: instala en una carpeta temporal. Windows: instala y desinstala de verdad, así
# que solo corre donde no haya un Luzly (pensado para CI); necesita Inno Setup.
# Usa compilaciones de depuración: las publicadas solo aceptan GitHub.
set -euo pipefail
cd "$(dirname "$0")/.."
NUEVA=99.0.0
ACTUAL=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target}
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

# La versión nueva es este mismo código con otro número.
mkdir -p "$T/codigo/desktop"
cp -R ../nucleo "$T/codigo/"
cp -R Cargo.lock build.rs src empaquetado "$T/codigo/desktop/"
sed "s/^version = \"$ACTUAL\"/version = \"$NUEVA\"/" Cargo.toml > "$T/codigo/desktop/Cargo.toml"
EXE=; [ "${OS:-}" = Windows_NT ] && EXE=.exe
cargo build
cp "$CARGO_TARGET_DIR/debug/luzly$EXE" "$T/actual$EXE"
(cd "$T/codigo/desktop" && cargo build)
cp "$CARGO_TARGET_DIR/debug/luzly$EXE" "$T/nueva$EXE"

case "$(uname -s)" in
Darwin)
	armar() { # binario, versión, carpeta
		local app="$3/Luzly.app"
		mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
		cp "$1" "$app/Contents/MacOS/luzly"
		sed "s/@VERSION@/$2/" empaquetado/macos/Info.plist > "$app/Contents/Info.plist"
		codesign --force --sign - "$app"
	}
	armar "$T/actual" "$ACTUAL" "$T/Aplicaciones"
	armar "$T/nueva" "$NUEVA" "$T/dmg"
	export LUZLY_PAQUETE="$T/luzly-$NUEVA-macos.dmg"
	hdiutil create -quiet -volname Luzly -srcfolder "$T/dmg" -format UDZO "$LUZLY_PAQUETE"
	export LUZLY_INSTALADO="$T/Aplicaciones/Luzly.app/Contents/MacOS/luzly"
	;;
Linux)
	ARQ=$(uname -m)
	armar() { # binario, versión
		local d="$T/luzly-$2-linux-$ARQ"
		mkdir -p "$d"
		cp "$1" "$d/luzly"
		cp empaquetado/linux/luzly.desktop empaquetado/linux/instalar.sh "$d/"
		cp empaquetado/iconos/luzly-256.png "$d/luzly.png"
	}
	armar "$T/actual" "$ACTUAL"
	armar "$T/nueva" "$NUEVA"
	export LUZLY_PAQUETE="$T/luzly-$NUEVA-linux-$ARQ.tar.gz"
	tar -C "$T" -czf "$LUZLY_PAQUETE" "luzly-$NUEVA-linux-$ARQ"
	# Cargo sigue usando la carpeta personal de verdad.
	export CARGO_HOME=${CARGO_HOME:-$HOME/.cargo} RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}
	export HOME="$T/casa"
	mkdir -p "$HOME"
	unset XDG_DATA_HOME XDG_CONFIG_HOME
	"$T/luzly-$ACTUAL-linux-$ARQ/instalar.sh"
	export LUZLY_INSTALADO="$HOME/.local/bin/luzly"
	;;
*)
	DESTINO="$(cygpath "$LOCALAPPDATA")/Programs/Luzly"
	[ ! -e "$DESTINO" ] || { echo "ya hay un Luzly instalado en $DESTINO"; exit 1; }
	armar() { # binario, versión
		MSYS_NO_PATHCONV=1 "/c/Program Files (x86)/Inno Setup 6/ISCC.exe" /Q "/DVersion=$2" \
			"/DBinario=$(cygpath -w "$1")" "/O$(cygpath -w "$T")" empaquetado/windows/luzly.iss
	}
	armar "$T/actual.exe" "$ACTUAL"
	armar "$T/nueva.exe" "$NUEVA"
	MSYS_NO_PATHCONV=1 "$T/luzly-$ACTUAL-windows-x64.exe" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
	trap 'MSYS_NO_PATHCONV=1 "$DESTINO/unins000.exe" /VERYSILENT /SUPPRESSMSGBOXES; rm -rf "$T" || true' EXIT
	export LUZLY_PAQUETE="$(cygpath -w "$T/luzly-$NUEVA-windows-x64.exe")"
	export LUZLY_INSTALADO="$(cygpath -w "$DESTINO/luzly.exe")"
	;;
esac
LUZLY_VERSION_NUEVA=$NUEVA cargo test --test actualizacion -- --ignored --nocapture
