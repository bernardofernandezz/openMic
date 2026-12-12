//! Minimal blocking client for the daemon socket.

use crate::protocol::{Command, Message, PROTOCOL_VERSION, Request, State, socket_path};
use anyhow::{Context, Result, bail};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
}

impl Client {
    pub fn connect() -> Result<Self> {
        let path = socket_path();
        let writer = UnixStream::connect(&path)
            .with_context(|| format!("o serviço openmicd não está rodando ({})", path.display()))?;
        Ok(Self {
            reader: BufReader::new(writer.try_clone()?),
            writer,
            next_id: 1,
        })
    }

    /// Send a command and wait for its reply, skipping pushed events.
    pub fn request(&mut self, command: Command) -> Result<Option<State>> {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_vec(&Request { id, command })?;
        line.push(b'\n');
        self.writer.write_all(&line)?;
        loop {
            if let Message::Reply {
                id: got,
                error,
                state,
            } = self.receive()?
                && got == id
            {
                if let Some(e) = error {
                    bail!(e);
                }
                return Ok(state.map(|s| *s));
            }
        }
    }

    pub fn state(&mut self) -> Result<State> {
        let s = self
            .request(Command::GetState)?
            .context("o serviço não enviou o estado")?;
        if s.protocol != PROTOCOL_VERSION {
            bail!("versões diferentes do serviço e do cliente; reinicie o serviço");
        }
        Ok(s)
    }

    /// Next message of any kind. Blocks.
    pub fn receive(&mut self) -> Result<Message> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            bail!("o serviço encerrou a conexão");
        }
        Ok(serde_json::from_str(&line)?)
    }
}
