//! The control channel between the engine and a host process: frames of
//! `[u32 json length][u32 blob length][json][blob]`, little endian.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::types::{GuiSize, GuiState, ParamInfo, PluginInfo};

const MAX_JSON: usize = 16 << 20;
const MAX_BLOB: usize = 256 << 20;

#[derive(Serialize, Deserialize, Debug)]
pub(crate) enum Request {
    Load {
        path: std::path::PathBuf,
        id: String,
        sample_rate: f64,
        max_block: u32,
        shm: std::path::PathBuf,
        /// The engine waits for every block: the host may take its time.
        offline: bool,
    },
    Params,
    SetParam {
        id: u32,
        value: f64,
    },
    SaveState,
    /// The state is the frame's blob.
    LoadState,
    Latency,
    Settle,
    /// Put the plugin's window inside the X11 window `parent`.
    GuiOpen {
        parent: u64,
    },
    /// The parent has been given this size.
    GuiResize {
        width: u32,
        height: u32,
    },
    GuiClose,
    GuiPoll,
}

#[derive(Serialize, Deserialize, Debug)]
pub(crate) enum Response {
    Loaded(PluginInfo),
    Params(Vec<ParamInfo>),
    Latency(u32),
    Gui(GuiSize),
    GuiState(GuiState),
    /// For `SaveState`, the state is the frame's blob.
    Ok,
    Error(String),
}

pub(crate) fn write_frame<T: Serialize>(
    w: &mut impl Write,
    msg: &T,
    blob: &[u8],
) -> io::Result<()> {
    let json = serde_json::to_vec(msg)?;
    if json.len() > MAX_JSON || blob.len() > MAX_BLOB {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    w.write_all(&(json.len() as u32).to_le_bytes())?;
    w.write_all(&(blob.len() as u32).to_le_bytes())?;
    w.write_all(&json)?;
    w.write_all(blob)?;
    w.flush()
}

pub(crate) fn read_frame<T: DeserializeOwned>(r: &mut impl Read) -> io::Result<(T, Vec<u8>)> {
    let mut head = [0u8; 8];
    r.read_exact(&mut head)?;
    let json_len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let blob_len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if json_len > MAX_JSON || blob_len > MAX_BLOB {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    let mut json = vec![0; json_len];
    r.read_exact(&mut json)?;
    let mut blob = vec![0; blob_len];
    r.read_exact(&mut blob)?;
    Ok((serde_json::from_slice(&json)?, blob))
}
