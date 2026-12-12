//! HTDemucs through ONNX Runtime.
//!
//! Works with ONNX graphs that contain only the network, such as the `htdemucs_fp32.onnx` export
//! from the `unblend` project: the STFT and inverse STFT are done here (see [`crate::demucs`]), and
//! the graph reads its geometry and stem names from its own metadata.

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use ort::session::Session;
use ort::value::Tensor;

use crate::demucs::{DemucsStft, Planes, BINS};
use crate::{ModelInfo, Separator, StereoChunk};

pub struct OrtSeparator {
    session: Session,
    info: ModelInfo,
    stft: DemucsStft,
}

impl OrtSeparator {
    /// Load a HTDemucs-style ONNX graph. `threads` of 0 lets ONNX Runtime choose.
    pub fn load(path: impl AsRef<Path>, threads: usize) -> Result<Self> {
        let path = path.as_ref();
        let env = ort::init()
            .with_name("mm-separate")
            .build()
            .map_err(ort_err)?;
        let mut builder = Session::builder(&env).map_err(ort_err)?;
        if threads > 0 {
            builder = builder.with_intra_threads(threads).map_err(ort_err)?;
        }
        let session = builder
            .commit_from_file(path)
            .map_err(ort_err)
            .with_context(|| format!("loading {}", path.display()))?;

        let meta = session.metadata().map_err(ort_err)?;
        let get = |key: &str| {
            meta.custom(key).ok_or_else(|| {
                anyhow!(
                    "{} has no `{key}` metadata; is it an unblend export?",
                    path.display()
                )
            })
        };
        let family = get("model_family")?;
        if family != "demucs" {
            bail!("only HTDemucs-style graphs are supported, this is `{family}`");
        }
        let num = |key: &str| -> Result<usize> {
            get(key)?
                .parse()
                .with_context(|| format!("metadata `{key}`"))
        };
        let stems: Vec<String> = parse_string_list(&get("sources")?)?;
        let info = ModelInfo {
            stems,
            sample_rate: num("sample_rate")? as u32,
            segment_frames: num("segment_samples")?,
            external_normalization: get("external_normalization")? == "true",
        };
        let stft = DemucsStft::new(num("stft_n_fft")?, num("stft_hop_length")?);
        drop(meta);
        Ok(Self {
            session,
            info,
            stft,
        })
    }
}

impl Separator for OrtSeparator {
    fn info(&self) -> &ModelInfo {
        &self.info
    }

    fn separate_chunk(&mut self, chunk: &StereoChunk, out: &mut [StereoChunk]) -> Result<()> {
        let seg = self.info.segment_frames;
        let stems = self.info.stems.len();
        let (sl, sr) = (self.stft.spec(&chunk.l), self.stft.spec(&chunk.r));
        let t = sl.frames;

        let mut audio = Vec::with_capacity(2 * seg);
        audio.extend_from_slice(&chunk.l);
        audio.extend_from_slice(&chunk.r);
        let mut re = Vec::with_capacity(2 * BINS * t);
        let mut im = Vec::with_capacity(2 * BINS * t);
        for p in [&sl, &sr] {
            re.extend_from_slice(&p.re);
            im.extend_from_slice(&p.im);
        }

        let outputs = self
            .session
            .run(ort::inputs![
                "audio" => Tensor::from_array(([1usize, 2, seg], audio)).map_err(ort_err)?,
                "spec_real" => Tensor::from_array(([1usize, 2, BINS, t], re)).map_err(ort_err)?,
                "spec_imag" => Tensor::from_array(([1usize, 2, BINS, t], im)).map_err(ort_err)?,
            ])
            .map_err(ort_err)?;

        let (_, wave) = outputs["out_wave"]
            .try_extract_tensor::<f32>()
            .map_err(ort_err)?;
        let (_, spec_re) = outputs["out_spec_real"]
            .try_extract_tensor::<f32>()
            .map_err(ort_err)?;
        let (_, spec_im) = outputs["out_spec_imag"]
            .try_extract_tensor::<f32>()
            .map_err(ort_err)?;
        if wave.len() != stems * 2 * seg || spec_re.len() != stems * 2 * BINS * t {
            bail!("the model returned unexpected output sizes");
        }

        let plane = BINS * t;
        for (s, stem) in out.iter_mut().enumerate() {
            for (c, dst) in [&mut stem.l, &mut stem.r].into_iter().enumerate() {
                let i = s * 2 + c;
                let p = Planes {
                    frames: t,
                    re: spec_re[i * plane..(i + 1) * plane].to_vec(),
                    im: spec_im[i * plane..(i + 1) * plane].to_vec(),
                };
                let freq = self.stft.ispec(&p, seg);
                let time = &wave[i * seg..(i + 1) * seg];
                for ((d, f), w) in dst.iter_mut().zip(&freq).zip(time) {
                    *d = f + w;
                }
            }
        }
        Ok(())
    }
}

fn ort_err<T>(e: ort::Error<T>) -> anyhow::Error {
    anyhow!("onnx runtime: {e}")
}

/// Parse a JSON array of strings such as `["drums", "bass"]` without a JSON dependency.
fn parse_string_list(s: &str) -> Result<Vec<String>> {
    let inner = s
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| anyhow!("`sources` metadata is not a list: {s}"))?;
    Ok(inner
        .split(',')
        .map(|p| p.trim().trim_matches('"').to_string())
        .filter(|p| !p.is_empty())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::parse_string_list;

    #[test]
    fn parses_the_sources_list() {
        assert_eq!(
            parse_string_list(r#"["drums", "bass","other", "vocals"]"#).unwrap(),
            vec!["drums", "bass", "other", "vocals"]
        );
        assert!(parse_string_list("drums").is_err());
    }
}
