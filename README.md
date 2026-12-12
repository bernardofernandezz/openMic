<p align="center">
  <img src="assets/icon.svg" width="96" height="96" alt="">
</p>

<h1 align="center">openMic</h1>

<p align="center">
  Equalizador, redução de ruído e controle do microfone USB no Linux.<br>
  Feito com atenção especial aos microfones <b>FIFINE</b>, funciona com os de outras marcas.
</p>

<p align="center">
  <img src="docs/screenshots/main.png" width="820" alt="Janela principal do openMic: mudo, ganho, medidores, ouvir o microfone, predefinições e equalizador">
</p>

O openMic faz no Linux o que os programas dos fabricantes fazem no Windows. Você ouve a própria
voz, equaliza, reduz o ruído e ajusta o ganho. O que você configura vale para **todos** os
aplicativos (Discord, OBS, navegador, jogos), com a janela aberta ou fechada, e continua valendo
depois de reiniciar o computador ou reconectar o microfone.

Os microfones FIFINE são reconhecidos e já entram ligados. Os de outras marcas aparecem na lista e
só são processados se você ligar.

> Projeto independente, sem vínculo com a FIFINE. A marca pertence aos seus donos.

## Instalar

```sh
curl -fsSL https://raw.githubusercontent.com/bernardofernandezz/openMic/master/install.sh | sh
```

O instalador:

1. confere as dependências e, no Arch e no Fedora, oferece instalar as que faltam (pede sua
   confirmação e a senha do `sudo`);
2. baixa o código e compila (a primeira vez leva alguns minutos);
3. instala em `~/.local`, só para o seu usuário, sem `sudo`;
4. liga o serviço `openmic`, que também passa a iniciar com a sua sessão.

Depois é só abrir o **openMic** pelo menu de aplicativos.

Para **atualizar**, rode o mesmo comando de novo. Para **remover**:

```sh
curl -fsSL https://raw.githubusercontent.com/bernardofernandezz/openMic/master/install.sh | sh -s -- --uninstall
```

<details>
<summary>Opções do instalador</summary>

Passe as opções depois de `sh -s --`, por exemplo `… | sh -s -- --yes`.

| Opção | O que faz |
| --- | --- |
| `--uninstall` | Remove o programa. Suas configurações ficam em `~/.config/openmic`. |
| `--yes`, `-y` | Instala as dependências do sistema sem perguntar. |
| `--ref NOME` | Instala outro ramo ou versão (padrão: `master`). |
| `--prefix DIR` | Instala em `DIR` em vez de `~/.local`. |
| `--no-start` | Não liga o serviço depois de instalar. |
| `--keep-build` | Guarda a compilação em `~/.cache/openmic`, para as próximas atualizações serem rápidas. |

Com pouca memória livre, o instalador compila com 2 tarefas por vez. Para escolher outro número:
`CARGO_BUILD_JOBS=1`.

</details>

### Requisitos

PipeWire com WirePlumber 0.5 ou mais novo, GTK 4.16, libadwaita 1.6, RNNoise e
[Rust](https://rustup.rs) 1.92 ou mais novo. Arch, Omarchy, Manjaro e Fedora 41 ou mais novo
atendem. O Ubuntu 24.04 e o Debian 12 são antigos demais.

Se preferir instalar as dependências por conta própria:

```sh
# Arch / Omarchy / Manjaro
sudo pacman -S --needed base-devel clang pkgconf rust pipewire wireplumber rnnoise gtk4 libadwaita

# Fedora
sudo dnf install gcc clang pkgconf-pkg-config rust cargo pipewire-devel wireplumber rnnoise-devel gtk4-devel libadwaita-devel glib2-devel
```

### A partir do código

```sh
git clone https://github.com/bernardofernandezz/openMic.git
cd openMic
./install.sh
```

## O que ele faz

- **Ganho e mudo no hardware**: mexe no pré-amplificador do próprio microfone.
- **Medidores com zonas**: verde, âmbar e vermelho, com a faixa ideal para a voz marcada. Avisa
  quando está alto demais.
- **Redução de ruído** em dois níveis: leve (RNNoise) e máxima (DeepFilterNet 3).
- **Equalizador** de 8 bandas arrastáveis, com o espectro da sua voz ao fundo.
- **Filtro de graves, portão de ruído, controle de sibilância, compressor e limitador.**
- **Ouvir o microfone** ao vivo, com ou sem efeitos, na saída que você escolher.
- **Testar minha voz**: grava alguns segundos e repete enquanto você mexe nos controles.
- **Ajuste automático**: ouve o ambiente, ouve você falar e configura tudo. Dá para desfazer.
- **Predefinições** prontas (Podcast, Streaming, Reuniões, Rádio…) e as suas.
- **Tema claro e escuro**, seguindo o sistema, e janela que se adapta a telas estreitas.

As gravações de teste e de ajuste ficam só na memória e são descartadas.

<p align="center">
  <img src="docs/screenshots/effects.png" width="49%" alt="Cartões de efeitos: redução de ruído, filtro de graves, portão, sibilância, compressor e limitador">
  <img src="docs/screenshots/calibration.png" width="49%" alt="Resultado do ajuste automático, com o que mudou e os botões Desfazer e Manter">
</p>
<p align="center">
  <img src="docs/screenshots/light.png" width="49%" alt="Janela principal no tema claro">
</p>

## Como as configurações "ficam" no microfone

O chip destes microfones só guarda ganho e mudo. Equalizador e redução de ruído precisam rodar no
computador, que é também como a maioria dos programas de microfone funciona.

Quem faz isso é o serviço `openmicd`. Ele se registra no WirePlumber como um *filtro inteligente*
daquele microfone, e o WirePlumber passa a encaminhar por ele todo aplicativo que abrir o
microfone, mesmo os que o escolhem pelo nome. Não é preciso selecionar outro dispositivo. Se o
serviço parar, os aplicativos voltam a receber o som original.

```
microfone ─► openmicd ─► Discord, OBS, navegador…
 (ganho)     filtro de graves ► ruído ► portão ► EQ ► sibilância ► compressor ► limitador
```

Quando nada está gravando, o microfone e o serviço dormem.

### Atraso

| Redução de ruído | Atraso do processamento |
| --- | --- |
| Desligada | 1,5 ms |
| Leve | 31,5 ms |
| Máxima | 41,5 ms |

Para se ouvir sem eco, use o som **original** no retorno.

## Terminal e atalhos

`openmicctl` cobre o dia a dia:

```sh
openmicctl status
openmicctl mute toggle
openmicctl preset Podcast
openmicctl gain 18
openmicctl denoise on --engine maxima --strength 90
openmicctl monitor toggle
openmicctl calibrate
```

No Hyprland, uma tecla de mudo que age no hardware:

```lua
-- hyprland.lua (no Omarchy, ~/.config/hypr/bindings.lua)
hl.bind("SUPER + F9", hl.dsp.exec_cmd("~/.local/bin/openmicctl mute toggle"))
```

```
# hyprland.conf (formato antigo)
bind = SUPER, F9, exec, ~/.local/bin/openmicctl mute toggle
```

## Problemas

- **A janela diz que o serviço não respondeu**: `systemctl --user enable --now openmic` liga o
  serviço, e `journalctl --user -u openmic` mostra o que aconteceu.
- **O microfone não aparece**: confira se o PipeWire o enxerga com `wpctl status`.
- Encontrou um erro? Abra uma [issue](https://github.com/bernardofernandezz/openMic/issues)
  com o modelo do microfone e a saída de `openmicctl status`.

## Desenvolvimento

| Pasta | Conteúdo |
| --- | --- |
| `crates/core` | DSP, predefinições, calibração, configuração e protocolo. Sem PipeWire nem GTK. |
| `crates/daemon` | `openmicd`: PipeWire e socket. |
| `crates/gui` | `openmic`: a janela (GTK 4 e libadwaita). |
| `crates/cli` | `openmicctl`. |

```sh
cargo test
cargo run -p openmic-daemon --bin openmicd --no-default-features   # sem DeepFilterNet, compila rápido
cargo run -p openmic-gui
```

A janela e o `openmicctl` conversam com o serviço por JSON, uma mensagem por linha, em
`$XDG_RUNTIME_DIR/openmic.sock` (ou no caminho de `OPENMIC_SOCKET`). O formato está em
`crates/core/src/protocol.rs`. As configurações ficam em `~/.config/openmic/config.json`.

## Licença

[MIT](LICENSE). Usa [RNNoise](https://github.com/xiph/rnnoise) (BSD) e
[DeepFilterNet](https://github.com/Rikorose/DeepFilterNet) (MIT/Apache-2.0).
