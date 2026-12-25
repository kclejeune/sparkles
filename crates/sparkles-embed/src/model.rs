//! A loaded model: tokenizer, encoder weights and the settings that turn token states into
//! vectors.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::{bert, xlm_roberta};
use serde::Deserialize;
use serde::de::IgnoredAny;
use tokenizers::{Tokenizer, TruncationDirection, TruncationParams, TruncationStrategy};

use crate::nomic::{self, NomicEncoder};
use crate::pooling::{normalize, pool, truncate};
use crate::qwen3::{self, Qwen3Encoder};
use crate::snapshot::{Arch, SnapshotConfig};
use crate::{Dtype, Error, Kind, Pooling, Result};

enum Encoder {
    Bert(bert::BertModel),
    XlmRoberta(xlm_roberta::XLMRobertaModel),
    Nomic(NomicEncoder),
    Qwen3(Qwen3Encoder),
}

/// Everything resolved from the snapshot and the caller's overrides.
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub pooling: Pooling,
    pub normalize: bool,
    pub max_tokens: usize,
    pub dimension: usize,
    pub query_prompt: String,
    pub document_prompt: String,
    pub left_padding: bool,
    pub append_eos: Option<u32>,
    pub pad_id: u32,
    pub lowercase: bool,
}

pub(crate) struct Loaded {
    encoder: Encoder,
    tokenizer: Tokenizer,
    pub settings: Settings,
    /// The bytes the weights take in memory at the chosen type.
    pub weight_bytes: u64,
    pub load_ms: u64,
}

fn cerr(e: candle_core::Error) -> Error {
    Error::Model(e.to_string())
}

/// The header of a safetensors file: a little-endian `u64` length, then this JSON object.
#[derive(Deserialize)]
struct Header {
    /// free-form strings, kept apart from the tensors
    #[serde(rename = "__metadata__")]
    _metadata: Option<IgnoredAny>,
    #[serde(flatten)]
    tensors: HashMap<String, Stored>,
}

#[derive(Deserialize)]
struct Stored {
    shape: Vec<u64>,
}

/// The longest header that the safetensors format allows, in bytes.
const MAX_HEADER: u64 = 100_000_000;

/// The number of elements in the tensors of the safetensors file `path`, read from its
/// header. The file is opened apart from Candle's mapping, so nothing that Candle checked
/// is taken for granted here.
fn stored_elements(path: &Path) -> Result<u64> {
    let bad = |e: &dyn std::fmt::Display| Error::Model(format!("{}: {e}", path.display()));
    let mut file = File::open(path).map_err(|e| bad(&e))?;
    let size = file.metadata().map_err(|e| bad(&e))?.len();
    let mut len = [0; 8];
    file.read_exact(&mut len).map_err(|e| bad(&e))?;
    let len = u64::from_le_bytes(len);
    if len > MAX_HEADER {
        return Err(bad(&format!(
            "its header of {len} bytes is over the limit of {MAX_HEADER}"
        )));
    }
    if len > size.saturating_sub(8) {
        return Err(bad(&format!(
            "its header of {len} bytes runs past the end of the file"
        )));
    }
    let mut header = vec![0; len as usize];
    file.read_exact(&mut header).map_err(|e| bad(&e))?;
    // refuses anything but white space after the object
    let header: Header = serde_json::from_slice(&header).map_err(|e| bad(&e))?;
    header
        .tensors
        .values()
        .try_fold(0u64, |sum, tensor| {
            let elements = tensor
                .shape
                .iter()
                .try_fold(1u64, |n, &dim| n.checked_mul(dim))?;
            sum.checked_add(elements)
        })
        .ok_or_else(|| bad(&"its tensor sizes overflow"))
}

/// The bytes that the tensors of `files` take in memory at `element` bytes each.
fn memory_bytes(files: &[PathBuf], element: u64) -> Result<u64> {
    let mut total = 0u64;
    for file in files {
        total = stored_elements(file)?
            .checked_mul(element)
            .and_then(|bytes| total.checked_add(bytes))
            .ok_or_else(|| Error::Model("the size of the weights overflows".into()))?;
    }
    Ok(total)
}

impl Loaded {
    pub fn load(cfg: &SnapshotConfig, settings: Settings, dtype: Dtype) -> Result<Loaded> {
        let start = Instant::now();
        let dtype = match dtype {
            Dtype::F32 => DType::F32,
            Dtype::Bf16 => DType::BF16,
        };
        let device = Device::Cpu;
        let mut tokenizer = Tokenizer::from_file(&cfg.tokenizer)
            .map_err(|e| Error::Snapshot(format!("tokenizer.json: {e}")))?;
        // the reserved place for an appended end-of-sequence token
        let max = settings.max_tokens - usize::from(settings.append_eos.is_some());
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: max,
                strategy: TruncationStrategy::LongestFirst,
                stride: 0,
                direction: TruncationDirection::Right,
            }))
            .map_err(|e| Error::Snapshot(format!("tokenizer.json: {e}")))?;
        tokenizer.with_padding(None);

        // SAFETY: read-only mapping of safetensors weight files; assumes the backing files
        // remain unchanged and untruncated while mapped (including for caller-supplied
        // `ModelSpec::dir` paths and any writer in this process or externally). Sparkles-managed
        // snapshots satisfy its side by staging files in a temporary directory and publishing
        // them once without in-place mutation.
        let vb = unsafe { VarBuilder::from_mmaped_safetensors(&cfg.weights, dtype, &device) }
            .map_err(cerr)?;
        let weight_bytes = memory_bytes(&cfg.weights, dtype.size_in_bytes() as u64)?;
        let parse = |what: &str, e: serde_json::Error| {
            Error::Snapshot(format!("config.json for {what}: {e}"))
        };
        let encoder = match cfg.arch {
            Arch::Bert => {
                if dtype != DType::F32 {
                    // BERT's extended mask multiplies f32::MIN, -inf in bf16, by zero
                    return Err(Error::Unsupported(
                        "bert runs in f32 only (Candle's padding mask overflows in bf16)".into(),
                    ));
                }
                let c: bert::Config =
                    serde_json::from_value(cfg.config.clone()).map_err(|e| parse("bert", e))?;
                Encoder::Bert(bert::BertModel::load(vb, &c).map_err(cerr)?)
            }
            Arch::XlmRoberta => {
                if dtype != DType::F32 {
                    return Err(Error::Unsupported(
                        "xlm-roberta runs in f32 only (Candle builds its attention mask in f32)"
                            .into(),
                    ));
                }
                let c: xlm_roberta::Config = serde_json::from_value(cfg.config.clone())
                    .map_err(|e| parse("xlm-roberta", e))?;
                let m = xlm_roberta::XLMRobertaModel::new(&c, vb.clone())
                    .or_else(|e| {
                        xlm_roberta::XLMRobertaModel::new(&c, vb.pp("roberta")).map_err(|_| e)
                    })
                    .map_err(cerr)?;
                Encoder::XlmRoberta(m)
            }
            Arch::NomicBert => {
                let c: nomic::Config = serde_json::from_value(cfg.config.clone())
                    .map_err(|e| parse("nomic_bert", e))?;
                Encoder::Nomic(NomicEncoder::load(&c, vb).map_err(cerr)?)
            }
            Arch::Qwen3 => {
                let c: qwen3::Config =
                    serde_json::from_value(cfg.config.clone()).map_err(|e| parse("qwen3", e))?;
                Encoder::Qwen3(Qwen3Encoder::load(&c, vb).map_err(cerr)?)
            }
        };
        Ok(Loaded {
            encoder,
            tokenizer,
            settings,
            weight_bytes,
            load_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// Embed one batch. The caller keeps batches small; the batch is padded to its
    /// longest text.
    pub fn embed(&self, texts: &[&str], kind: Kind) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let s = &self.settings;
        let prompt = match kind {
            Kind::Query => s.query_prompt.as_str(),
            Kind::Document => s.document_prompt.as_str(),
        };
        let inputs: Vec<String> = texts
            .iter()
            .map(|t| {
                let t = format!("{prompt}{t}");
                if s.lowercase { t.to_lowercase() } else { t }
            })
            .collect();
        let enc = self
            .tokenizer
            .encode_batch(inputs, true)
            .map_err(|e| Error::Model(format!("tokenizer: {e}")))?;
        let mut rows: Vec<(Vec<u32>, Vec<u32>)> = enc
            .iter()
            .map(|e| (e.get_ids().to_vec(), e.get_type_ids().to_vec()))
            .collect();
        if let Some(eos) = s.append_eos {
            for (ids, types) in &mut rows {
                if ids.last() != Some(&eos) {
                    ids.push(eos);
                    types.push(0);
                }
            }
        }
        let b = rows.len();
        let l = rows.iter().map(|r| r.0.len()).max().unwrap_or(0).max(1);
        let mut ids = vec![s.pad_id; b * l];
        let mut types = vec![0u32; b * l];
        let mut mask = vec![0u32; b * l];
        for (r, (ri, rt)) in rows.iter().enumerate() {
            let off = if s.left_padding { l - ri.len() } else { 0 };
            for (j, (&i, &t)) in ri.iter().zip(rt).enumerate() {
                ids[r * l + off + j] = i;
                types[r * l + off + j] = t;
                mask[r * l + off + j] = 1;
            }
        }
        let dev = Device::Cpu;
        let ids_t = Tensor::from_vec(ids, (b, l), &dev).map_err(cerr)?;
        let types_t = Tensor::from_vec(types, (b, l), &dev).map_err(cerr)?;
        let mask_t = Tensor::from_vec(mask.clone(), (b, l), &dev).map_err(cerr)?;
        let out = match &self.encoder {
            Encoder::Bert(m) => m.forward(&ids_t, &types_t, Some(&mask_t)),
            Encoder::XlmRoberta(m) => m.forward(&ids_t, &mask_t, &types_t, None, None, None),
            Encoder::Nomic(m) => m.forward(&ids_t, &types_t, &mask),
            Encoder::Qwen3(m) => m.forward(&ids_t, &mask),
        }
        .map_err(cerr)?;
        let (_, _, h) = out.dims3().map_err(cerr)?;
        let flat: Vec<f32> = out
            .to_dtype(DType::F32)
            .and_then(|t| t.flatten_all())
            .and_then(|t| t.to_vec1())
            .map_err(cerr)?;
        let mut vs = pool(s.pooling, &flat, &mask, b, l, h);
        for v in &mut vs {
            if s.normalize {
                normalize(v);
            }
            truncate(v, s.dimension, s.normalize);
        }
        Ok(vs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_elements_come_from_the_header_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.safetensors");
        // the metadata has a key named as a tensor's field, and `s` is a scalar
        let header = br#"{"__metadata__":{"format":"pt","shape":"x"},
            "a":{"dtype":"F32","shape":[2,3],"data_offsets":[0,24]},
            "e":{"dtype":"F32","shape":[0,7],"data_offsets":[24,24]},
            "s":{"dtype":"F32","shape":[],"data_offsets":[24,28]}}   "#;
        let mut file = (header.len() as u64).to_le_bytes().to_vec();
        file.extend_from_slice(header);
        file.extend_from_slice(&[0xff; 28]);
        std::fs::write(&path, &file).unwrap();
        assert_eq!(stored_elements(&path).unwrap(), 7);
        let files = [path.clone(), path];
        assert_eq!(memory_bytes(&files, 2).unwrap(), 28);
    }

    /// A file of `header` under the length `declared`, or its own.
    fn weights(path: &Path, declared: Option<u64>, header: &str) {
        let len = declared.unwrap_or(header.len() as u64);
        let mut file = len.to_le_bytes().to_vec();
        file.extend_from_slice(header.as_bytes());
        std::fs::write(path, file).unwrap();
    }

    fn refused<T: std::fmt::Debug>(result: Result<T>, why: &str) {
        match result {
            Err(Error::Model(e)) => assert!(e.contains(why), "{e}"),
            other => panic!("expected `{why}`, got {other:?}"),
        }
    }

    #[test]
    fn malformed_header_lengths_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.safetensors");
        std::fs::write(&path, [0; 7]).unwrap();
        refused(stored_elements(&path), "model.safetensors");
        weights(&path, Some(3), "{}");
        refused(stored_elements(&path), "past the end of the file");
        weights(&path, Some(u64::MAX), "{}");
        refused(stored_elements(&path), "over the limit");
        // sparse, and long enough to hold the header it declares
        weights(&path, Some(MAX_HEADER + 1), "{}");
        let file = File::options().write(true).open(&path).unwrap();
        file.set_len(8 + MAX_HEADER + 1).unwrap();
        refused(stored_elements(&path), "over the limit");
        // too short for the object, and long enough to take in bytes after it
        weights(&path, Some(1), "{}");
        refused(stored_elements(&path), "EOF");
        weights(&path, None, "{}x");
        refused(stored_elements(&path), "trailing characters");
        weights(&path, None, "{}  ");
        assert_eq!(stored_elements(&path).unwrap(), 0);
    }

    #[test]
    fn overflowing_tensor_sizes_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model.safetensors");
        let max = u64::MAX;
        weights(&path, None, &format!(r#"{{"a":{{"shape":[{max},2]}}}}"#));
        refused(stored_elements(&path), "overflow");
        weights(
            &path,
            None,
            &format!(r#"{{"a":{{"shape":[{max}]}},"b":{{"shape":[1]}}}}"#),
        );
        refused(stored_elements(&path), "overflow");
        weights(&path, None, &format!(r#"{{"a":{{"shape":[{max}]}}}}"#));
        assert_eq!(stored_elements(&path).unwrap(), max);
        let files = [path.clone(), path];
        assert_eq!(memory_bytes(&files[..1], 1).unwrap(), max);
        refused(memory_bytes(&files[..1], 2), "overflows");
        refused(memory_bytes(&files, 1), "overflows");
    }
}
