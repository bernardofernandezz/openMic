//! `openmicctl`: the everyday controls, for scripts and key bindings.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use openmic_core::calibrate::CalibrationError;
use openmic_core::client::Client;
use openmic_core::params::DenoiseEngine;
use openmic_core::protocol::{CalibrationStatus, Command, Device, Message, Monitor, State};
use std::io::Write;

#[derive(Parser)]
#[command(
    name = "openmicctl",
    version,
    about = "Controla o openMic pelo terminal"
)]
struct Args {
    /// Microfone (chave ou parte do nome). Padrão: o selecionado.
    #[arg(short, long, global = true)]
    device: Option<String>,
    #[command(subcommand)]
    action: Action,
}

#[derive(Clone, Copy, ValueEnum)]
enum Switch {
    On,
    Off,
    Toggle,
}

impl Switch {
    fn apply(self, current: bool) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
            Self::Toggle => !current,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Engine {
    /// RNNoise
    Leve,
    /// DeepFilterNet 3
    Maxima,
}

#[derive(Subcommand)]
enum Action {
    /// Mostra os microfones e suas configurações
    Status {
        /// Estado completo em JSON
        #[arg(long)]
        json: bool,
    },
    /// Liga ou desliga todo o processamento
    Processing { state: Switch },
    /// Silencia o microfone no hardware
    Mute { state: Switch },
    /// Ajusta o ganho do microfone em dB
    Gain {
        #[arg(allow_negative_numbers = true)]
        db: f32,
    },
    /// Lista as predefinições, ou aplica uma
    Preset { name: Option<String> },
    /// Ouvir o próprio microfone. Fica aberto até Ctrl+C ou `monitor off`
    Monitor {
        state: Switch,
        /// Volume de 0 a 100
        #[arg(short, long, value_parser = clap::value_parser!(u8).range(0..=100))]
        volume: Option<u8>,
    },
    /// Redução de ruído
    Denoise {
        state: Switch,
        #[arg(short, long)]
        engine: Option<Engine>,
        /// Intensidade de 0 a 100
        #[arg(short, long, value_parser = clap::value_parser!(u8).range(0..=100))]
        strength: Option<u8>,
    },
    /// Ajuste automático: ouve o ambiente e depois a sua voz
    Calibrate,
    /// Medidor de nível ao vivo (Ctrl+C para sair)
    Meter,
}

fn main() {
    if let Err(e) = run(Args::parse()) {
        eprintln!("openmicctl: {e:#}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<()> {
    let mut client = Client::connect()?;
    let state = client.state()?;
    if let Action::Status { json } = args.action {
        if json {
            println!("{}", serde_json::to_string_pretty(&state)?);
        } else {
            print_status(&state);
        }
        return Ok(());
    }
    if let Action::Preset { name: None } = args.action {
        for p in &state.presets {
            println!("{:<24} {}", p.name, p.description);
        }
        return Ok(());
    }

    let dev = pick(&state, args.device.as_deref())?.clone();
    let device = dev.key.clone();
    let mut chain = dev.settings.chain;
    let command = match args.action {
        Action::Status { .. } | Action::Preset { name: None } => unreachable!("handled above"),
        Action::Processing { state } => Command::SetEnabled {
            device,
            enabled: state.apply(dev.settings.enabled),
        },
        Action::Mute { state } => {
            let muted = dev
                .hardware
                .context("este microfone não tem controle de mudo")?
                .muted;
            Command::SetMuted {
                device,
                muted: state.apply(muted),
            }
        }
        Action::Gain { db } => Command::SetHardwareGain {
            device,
            gain_db: db,
        },
        Action::Preset { name: Some(name) } => {
            let wanted = name.to_lowercase();
            let preset = state
                .presets
                .iter()
                .find(|p| p.name.to_lowercase() == wanted)
                .with_context(|| format!("não existe a predefinição \"{name}\""))?;
            Command::ApplyPreset {
                device,
                name: preset.name.clone(),
            }
        }
        Action::Monitor {
            state: switch,
            volume,
        } => {
            if args.device.is_some() {
                client.request(Command::Select { device })?;
            }
            let mut monitor = state.monitor.clone();
            monitor.enabled = switch.apply(monitor.enabled);
            if let Some(v) = volume {
                monitor.volume = v as f32 / 100.0;
            }
            return listen(&mut client, monitor);
        }
        Action::Denoise {
            state,
            engine,
            strength,
        } => {
            chain.denoise.enabled = state.apply(chain.denoise.enabled);
            if let Some(e) = engine {
                chain.denoise.engine = match e {
                    Engine::Leve => DenoiseEngine::Rnnoise,
                    Engine::Maxima => DenoiseEngine::DeepFilter,
                };
            }
            if let Some(s) = strength {
                chain.denoise.strength = s as f32 / 100.0;
            }
            Command::SetChain { device, chain }
        }
        Action::Calibrate => return calibrate(&mut client, device),
        Action::Meter => {
            if args.device.is_some() {
                client.request(Command::Select { device })?;
            }
            return meter(&mut client);
        }
    };
    client.request(command)?;
    Ok(())
}

fn pick<'a>(state: &'a State, wanted: Option<&str>) -> Result<&'a Device> {
    let found = match wanted {
        Some(w) => {
            let w = w.to_lowercase();
            state
                .devices
                .iter()
                .find(|d| d.key.to_lowercase() == w || d.name.to_lowercase().contains(&w))
        }
        None => state
            .devices
            .iter()
            .find(|d| Some(&d.key) == state.selected.as_ref())
            .or_else(|| state.devices.first()),
    };
    match found {
        Some(d) => Ok(d),
        None if state.devices.is_empty() => bail!("nenhum microfone conectado"),
        None => bail!("microfone não encontrado; veja `openmicctl status`"),
    }
}

fn print_status(state: &State) {
    if state.devices.is_empty() {
        println!("Nenhum microfone conectado.");
    }
    for d in &state.devices {
        let selected = if Some(&d.key) == state.selected.as_ref() {
            "*"
        } else {
            " "
        };
        println!("{selected} {}  [{}]", d.name, d.key);
        let on = if d.settings.enabled {
            "ligado"
        } else {
            "desligado"
        };
        println!("    processamento  {on}, {:.0} ms de atraso", d.latency_ms);
        match d.preset_status(&state.presets) {
            Some((name, modified)) => {
                println!(
                    "    predefinição   {name}{}",
                    if modified { " (modificada)" } else { "" }
                );
            }
            None => println!("    predefinição   personalizada"),
        }
        if let Some(h) = d.hardware {
            let muted = if h.muted { " (mudo)" } else { "" };
            println!(
                "    ganho          {:.1} dB, de {:.0} a {:.0}{muted}",
                h.gain_db, h.min_db, h.max_db
            );
        }
        let n = &d.settings.chain.denoise;
        if n.enabled {
            let engine = match n.engine {
                DenoiseEngine::Rnnoise => "leve",
                DenoiseEngine::DeepFilter => "máxima",
            };
            println!(
                "    ruído          redução {engine}, {:.0}%",
                n.strength * 100.0
            );
        }
        if d.in_use {
            println!("    em uso por um aplicativo");
        }
    }
}

fn calibrate(client: &mut Client, device: String) -> Result<()> {
    client.request(Command::Subscribe { meters: false })?;
    client.request(Command::StartCalibration { device })?;
    let mut speaking = false;
    loop {
        let Message::Calibration(status) = client.receive()? else {
            continue;
        };
        match status {
            CalibrationStatus::Noise { progress } => progress_line("Fique em silêncio", progress),
            CalibrationStatus::Speech { progress } => {
                if !std::mem::replace(&mut speaking, true) {
                    println!();
                }
                progress_line("Agora fale normalmente", progress);
            }
            CalibrationStatus::Done { result } => {
                println!(
                    "\nPronto. Ruído {:.0} dB, voz {:.0} dB.",
                    result.noise_db, result.speech_db
                );
                if let Some(g) = result.hw_gain_db {
                    println!("Ganho do microfone ajustado para {g:.1} dB.");
                }
                return Ok(());
            }
            CalibrationStatus::Failed { error } => {
                println!();
                bail!(match error {
                    CalibrationError::NoSpeech =>
                        "não ouvi sua voz acima do ruído; fale mais perto do microfone",
                    CalibrationError::Silent => "o microfone está mudo",
                    CalibrationError::Interrupted => "a gravação foi interrompida",
                });
            }
            CalibrationStatus::Cancelled => bail!("ajuste cancelado"),
        }
    }
}

fn progress_line(label: &str, progress: f32) {
    let filled = (progress.clamp(0.0, 1.0) * 30.0) as usize;
    print!(
        "\r{label:<24} [{}{}]",
        "=".repeat(filled),
        " ".repeat(30 - filled)
    );
    let _ = std::io::stdout().flush();
}

/// The service stops monitoring when whoever turned it on goes away, so stay
/// until it is turned off. A second `monitor toggle` ends both processes.
fn listen(client: &mut Client, monitor: Monitor) -> Result<()> {
    let enabled = monitor.enabled;
    client.request(Command::SetMonitor { monitor })?;
    if !enabled {
        return Ok(());
    }
    client.request(Command::Subscribe { meters: false })?;
    println!("Ouvindo o microfone. Use fones para não dar microfonia. Ctrl+C para parar.");
    loop {
        if let Message::State(s) = client.receive()?
            && !s.monitor.enabled
        {
            return Ok(());
        }
    }
}

fn meter(client: &mut Client) -> Result<()> {
    client.request(Command::Subscribe { meters: true })?;
    loop {
        if let Message::Meters(m) = client.receive()? {
            let bar = |db: f32| {
                let n = ((db + 60.0) / 2.0).clamp(0.0, 30.0) as usize;
                format!("{}{}", "#".repeat(n), "-".repeat(30 - n))
            };
            print!(
                "\rentrada {} {:>6.1} dB   saída {} {:>6.1} dB ",
                bar(m.in_rms_db),
                m.in_peak_db,
                bar(m.out_rms_db),
                m.out_peak_db
            );
            std::io::stdout().flush()?;
        }
    }
}
