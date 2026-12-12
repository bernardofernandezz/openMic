#!/bin/sh
# openMic: instalador para o usuário atual (sem sudo para instalar o programa).
#
#   curl -fsSL https://raw.githubusercontent.com/bernardofernandezz/openMic/master/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/bernardofernandezz/openMic/master/install.sh | sh -s -- --uninstall
#   ./install.sh              (de dentro de uma cópia do repositório)
#
# Opções:
#   --uninstall     remove o programa (suas configurações ficam em ~/.config/openmic)
#   --ref NOME      instala outro ramo ou versão (padrão: master)
#   --prefix DIR    instala em DIR em vez de ~/.local
#   --yes, -y       instala as dependências do sistema sem perguntar
#   --no-start      não liga o serviço depois de instalar
#   --keep-build    guarda a compilação em ~/.cache/openmic para atualizar mais rápido
#
# Variáveis: PREFIX, UNIT_DIR, NO_START, OPENMIC_REF, CARGO_TARGET_DIR, CARGO_BUILD_JOBS.
set -eu

# Tudo fica dentro de main, que só roda depois de lido inteiro: com "curl | sh",
# um comando que leia a entrada padrão não consegue engolir o resto do script.
main() {
    unset CDPATH
    # O rustup só põe ~/.cargo/bin no PATH de terminais novos.
    cargo_bin=${CARGO_HOME:-$HOME/.cargo}/bin
    if [ -x "$cargo_bin/cargo" ]; then PATH=$cargo_bin:$PATH; fi

    repo=bernardofernandezz/openMic
    app_id=io.github.bernardofernandezz.OpenMic
    service=openmic.service
    min_rust=1.92

    ref=${OPENMIC_REF:-master}
    prefix=${PREFIX:-$HOME/.local}
    units=${UNIT_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user}
    cache=${XDG_CACHE_HOME:-$HOME/.cache}/openmic
    no_start=${NO_START:-}
    yes=
    keep=
    prefix_opt=${PREFIX:+1}
    action=install

    if [ -t 1 ]; then
        bold=$(printf '\033[1m') red=$(printf '\033[31m') green=$(printf '\033[32m') reset=$(printf '\033[0m')
    else
        bold= red= green= reset=
    fi
    say() { printf '%s==>%s %s\n' "$bold" "$reset" "$*"; }
    ok() { printf '%s✓%s %s\n' "$green" "$reset" "$*"; }
    die() { printf '%serro:%s %s\n' "$red" "$reset" "$*" >&2; exit 1; }

    usage() { sed -n '2,17s/^# \{0,1\}//p' "$0" 2>/dev/null || echo "Veja https://github.com/$repo"; }

    while [ $# -gt 0 ]; do
        case $1 in
            --uninstall) action=uninstall ;;
            --ref) [ $# -ge 2 ] || die "--ref precisa de um nome"; ref=$2; shift ;;
            --ref=*) ref=${1#*=} ;;
            --prefix) [ $# -ge 2 ] || die "--prefix precisa de uma pasta"; prefix=$2; prefix_opt=1; shift ;;
            --prefix=*) prefix=${1#*=}; prefix_opt=1 ;;
            -y | --yes) yes=1 ;;
            --no-start) no_start=1 ;;
            --keep-build) keep=1 ;;
            -h | --help) usage; exit 0 ;;
            *) die "opção desconhecida: $1 (use --help)" ;;
        esac
        shift
    done
    case $prefix in /*) ;; *) prefix=$(pwd)/$prefix ;; esac
    case $prefix in
        *[\|\&%\$\\\"\`]* | *'
'*) die "a pasta de instalação não pode ter | & % \$ \\ \" \` nem quebra de linha: $prefix" ;;
    esac

    [ "$(id -u)" -ne 0 ] || die "rode como seu usuário, sem sudo: o openMic é instalado só para você."
    [ "$(uname -s)" = Linux ] || die "o openMic só funciona no Linux."

    has() { command -v "$1" >/dev/null 2>&1; }

    have_systemd() { has systemctl && systemctl --user show-environment >/dev/null 2>&1; }

    refresh_desktop() {
        has update-desktop-database && update-desktop-database -q "$prefix/share/applications" 2>/dev/null || true
        # Criar um cache novo esconderia ícones de outros programas: só atualiza se já existir.
        icons=$prefix/share/icons/hicolor
        [ ! -d "$icons" ] || touch "$icons"
        if [ -f "$icons/icon-theme.cache" ] && has gtk4-update-icon-cache; then
            gtk4-update-icon-cache -qtf "$icons" 2>/dev/null || true
        fi
    }

    # ---------------------------------------------------------------- remover

    if [ $action = uninstall ]; then
        # Sem --prefix, descobre onde foi instalado pelo serviço.
        if [ -z "$prefix_opt" ] && [ -f "$units/$service" ]; then
            was=$(sed -n 's|^ExecStart="\(.*\)/bin/openmicd"$|\1|p' "$units/$service")
            if [ -n "$was" ]; then prefix=$was; fi
        fi
        icon=$prefix/share/icons/hicolor/scalable/apps/$app_id.svg
        if have_systemd; then
            systemctl --user disable --now "$service" 2>/dev/null || true
        fi
        rm -f "$prefix/bin/openmicd" "$prefix/bin/openmicctl" "$prefix/bin/openmic" \
            "$prefix/share/applications/$app_id.desktop" "$icon" "$units/$service" \
            "$units/default.target.wants/$service"
        have_systemd && systemctl --user daemon-reload || true
        refresh_desktop
        rm -rf "$cache"
        ok "openMic removido de $prefix. Suas configurações continuam em ${XDG_CONFIG_HOME:-~/.config}/openmic."
        exit 0
    fi

    icon=$prefix/share/icons/hicolor/scalable/apps/$app_id.svg

    # ---------------------------------------------------------------- dependências

    # Responde sim ou não pelo terminal, mesmo quando o script chega por "curl | sh".
    confirm() {
        [ -z "$yes" ] || return 0
        (exec </dev/tty) 2>/dev/null || return 1
        printf '%s [S/n] ' "$1" >/dev/tty
        read -r answer </dev/tty || return 1
        case $answer in '' | [sS]*) return 0 ;; *) return 1 ;; esac
    }

    version_ge() { # version_ge 1.99.0 1.92
        [ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n1)" = "$2" ]
    }

    rust_ok() {
        has cargo && has rustc || return 1
        v=$(rustc --version 2>/dev/null | awk '{print $2}')
        [ -n "$v" ] && version_ge "$v" "$min_rust"
    }

    missing() {
        out=
        rust_ok || out="$out rust≥$min_rust"
        has cc || has gcc || out="$out compilador-C"
        has pkg-config || out="$out pkg-config"
        has clang || ls /usr/lib*/libclang*.so* /usr/lib/*/libclang*.so* >/dev/null 2>&1 || out="$out libclang"
        has glib-compile-resources || out="$out glib-compile-resources"
        if has pkg-config; then
            for lib in 'libpipewire-0.3 >= 1.0' rnnoise 'gtk4 >= 4.16' 'libadwaita-1 >= 1.6'; do
                pkg-config --exists "$lib" 2>/dev/null || out="$out $(echo "$lib" | tr -d ' ')"
            done
        fi
        echo "$out"
    }

    distro_install() {
        distro=
        if [ -r /etc/os-release ]; then
            # shellcheck disable=SC1091
            distro=$(. /etc/os-release && echo "${ID:-} ${ID_LIKE:-}")
        fi
        case " $distro " in
            *" arch "*)
                pkgs="base-devel clang pkgconf pipewire wireplumber rnnoise gtk4 libadwaita"
                rust_ok || has rustup || pkgs="$pkgs rust"
                cmd="sudo pacman -S --needed${yes:+ --noconfirm} $pkgs" ;;
            *" fedora "*)
                pkgs="gcc clang pkgconf-pkg-config pipewire-devel wireplumber rnnoise-devel gtk4-devel libadwaita-devel glib2-devel"
                rust_ok || has rustup || pkgs="$pkgs rust cargo"
                cmd="sudo dnf install -y $pkgs" ;;
            *) return 1 ;;
        esac
        say "Faltam dependências do sistema. Este comando instala tudo:"
        echo "    $cmd"
        confirm "Rodar agora (vai pedir a senha do sudo)?" || return 1
        if [ -z "$yes" ] && (exec </dev/tty) 2>/dev/null; then
            $cmd </dev/tty
        else
            $cmd
        fi
    }

    need=$(missing)
    if [ -n "$need" ]; then
        say "Faltando:$need"
        if distro_install; then
            need=$(missing)
        fi
    fi
    if [ -n "$need" ]; then
        case $need in
            *rust*)
                if has rustup; then
                    echo "Atualize o Rust para $min_rust ou mais novo:"
                    echo "    rustup update stable && rustup default stable"
                else
                    echo "Rust $min_rust ou mais novo: instale pelo rustup (https://rustup.rs):"
                    echo "    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
                fi
                ;;
        esac
        die "instale o que falta (${need# }) e rode o instalador de novo. O README lista os pacotes de cada distribuição."
    fi
    ok "Dependências encontradas."

    # ---------------------------------------------------------------- código

    here=
    case $0 in
        */install.sh | install.sh)
            d=$(cd -- "$(dirname -- "$0")" >/dev/null 2>&1 && pwd)
            if [ -f "$d/Cargo.toml" ] && [ -d "$d/crates/daemon" ]; then here=$d; fi ;;
    esac

    if [ -n "$here" ]; then
        src=$here
        target=${CARGO_TARGET_DIR:-$src/target}
        say "Usando o código desta pasta: $src"
    else
        has tar || die "falta o comando tar."
        src=$cache/src
        target=${CARGO_TARGET_DIR:-$cache/target}
        url=https://github.com/$repo/archive/$ref.tar.gz
        say "Baixando openMic ($ref)…"
        rm -rf "$src"
        mkdir -p "$src"
        archive=$cache/openmic.tar.gz
        if has curl; then
            curl -fsSL -o "$archive" "$url" </dev/null || die "não consegui baixar $url (a versão '$ref' existe?)"
        elif has wget; then
            wget -qO "$archive" "$url" </dev/null || die "não consegui baixar $url (a versão '$ref' existe?)"
        else
            die "falta curl ou wget para baixar o código."
        fi
        tar -xzf "$archive" -C "$src" --strip-components=1 || die "o arquivo baixado de $url está corrompido."
        rm -f "$archive"
        [ -f "$src/Cargo.toml" ] || die "o download de $url não trouxe o código esperado."
    fi

    case $target in /*) ;; *) target=$(pwd)/$target ;; esac

    # ---------------------------------------------------------------- compilar

    say "Compilando (a primeira vez leva alguns minutos)…"
    mem_kb=$(awk '/MemAvailable/ {print $2}' /proc/meminfo 2>/dev/null || echo 0)
    if [ -z "${CARGO_BUILD_JOBS:-}" ] && [ "${mem_kb:-0}" -lt 4000000 ]; then
        # Pouca memória livre: menos compilações ao mesmo tempo para não travar o computador.
        export CARGO_BUILD_JOBS=2
        echo "    Pouca memória livre: compilando com 2 tarefas por vez."
    fi
    nice=
    has nice && nice="nice -n 10"
    (cd "$src" && $nice cargo build --release --locked --target-dir "$target" </dev/null)

    # ---------------------------------------------------------------- instalar

    bin=$prefix/bin
    install -Dm755 -t "$bin" "$target/release/openmicd" "$target/release/openmicctl" "$target/release/openmic"
    install -Dm644 "$src/assets/icon.svg" "$icon"
    mkdir -p "$prefix/share/applications" "$units"
    sed "s|^Exec=.*|Exec=\"$bin/openmic\"|" "$src/packaging/$app_id.desktop" >"$prefix/share/applications/$app_id.desktop"
    sed "s|@BINDIR@|$bin|" "$src/packaging/openmic.service.in" >"$units/$service"
    refresh_desktop
    ok "Instalado em $prefix."

    if [ -z "$here" ] && [ -z "$keep" ]; then
        rm -rf "$cache"
    fi

    if [ -n "$no_start" ]; then
        if have_systemd; then
            systemctl --user daemon-reload || true
            if systemctl --user is-active -q "$service" 2>/dev/null; then
                echo "O serviço antigo continua rodando. Para usar a versão nova: systemctl --user restart openmic"
            fi
        fi
    elif have_systemd; then
        if systemctl --user daemon-reload && systemctl --user enable -q "$service" &&
            systemctl --user restart "$service"; then
            sleep 1
            if "$bin/openmicctl" status </dev/null >/dev/null 2>&1; then
                ok "Serviço openmic ligado."
            else
                echo "O serviço não respondeu. Veja o que aconteceu com: journalctl --user -u openmic"
            fi
        else
            echo "Não consegui ligar o serviço. Veja: systemctl --user status openmic"
        fi
    else
        echo "Não encontrei o systemd do usuário. Deixe o serviço rodando com: $bin/openmicd &"
    fi

    echo
    echo "${bold}Pronto!${reset} Abra o ${bold}openMic${reset} pelo menu de aplicativos."
    case ":$PATH:" in
        *":$bin:"*) ;;
        *) echo "Para usar o openmicctl no terminal, acrescente $bin ao PATH." ;;
    esac
}

main "$@"
