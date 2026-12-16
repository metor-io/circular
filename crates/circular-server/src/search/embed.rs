//! Turning issue text into vectors (plan 06 §3.4, D34, D95).

use std::path::Path;

use candle_core::{DType, Device, IndexOp, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::bert::{BertModel, Config};
use sha2::{Digest, Sha256};
use tokenizers::{PaddingParams, Tokenizer, TruncationParams};

use crate::error::{Result, ServerError};

/// The vector size bge-small-en-v1.5 produces, and the index column's.
pub const DIM: usize = 384;
/// The longest input the model reads, in tokens.
pub const MAX_TOKENS: usize = 512;
/// bge's instruction for short retrieval queries. Documents go in without it.
const QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";

/// bge-small-en-v1.5 through candle's BERT, on the CPU.
pub struct BgeModel {
    model: BertModel,
    tokenizer: Tokenizer,
    device: Device,
}

impl std::fmt::Debug for BgeModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BgeModel").finish_non_exhaustive()
    }
}

/// What embeds text.
#[derive(Debug)]
pub enum Embedder {
    /// The real model (D34): CLS pooling, L2-normalized.
    Bge(Box<BgeModel>),
    /// A deterministic stand-in for tests (D95): each word hashes into a bucket, so texts that
    /// share words are near and others aren't. Normalized like the real model.
    Hash,
}

fn model_error(e: impl std::fmt::Display) -> ServerError {
    ServerError::Model(e.to_string())
}

impl Embedder {
    /// Loads bge-small-en-v1.5 from `dir`, which holds `model.safetensors`, `tokenizer.json`
    /// and `config.json`.
    pub fn load(dir: &Path) -> Result<Self> {
        let file = |name: &str| {
            let p = dir.join(name);
            if p.is_file() {
                Ok(p)
            } else {
                Err(ServerError::Model(format!("{} is missing", p.display())))
            }
        };
        let config: Config =
            serde_json::from_slice(&std::fs::read(file("config.json")?).map_err(model_error)?)
                .map_err(model_error)?;
        if config.hidden_size != DIM {
            return Err(ServerError::Model(format!(
                "the model makes {}-dimensional vectors, not {DIM}",
                config.hidden_size
            )));
        }
        let mut tokenizer = Tokenizer::from_file(file("tokenizer.json")?).map_err(model_error)?;
        tokenizer.with_padding(Some(PaddingParams::default()));
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: MAX_TOKENS,
                ..TruncationParams::default()
            }))
            .map_err(model_error)?;
        let device = Device::Cpu;
        // Read rather than mapped: the crate has no unsafe code, and the file is 130 MB, once.
        let weights = std::fs::read(file("model.safetensors")?).map_err(model_error)?;
        let vb = VarBuilder::from_buffered_safetensors(weights, DType::F32, &device)
            .map_err(model_error)?;
        let model = BertModel::load(vb, &config).map_err(model_error)?;
        Ok(Self::Bge(Box::new(BgeModel {
            model,
            tokenizer,
            device,
        })))
    }

    /// The name stored with each vector; a different name means a full reindex.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Bge(_) => "bge-small-en-v1.5",
            Self::Hash => "hash",
        }
    }

    /// The lowest cosine similarity a vector candidate may have (D192). bge-small rates
    /// unrelated text around 0.5 and related text from about 0.68, so its floor sits between;
    /// the hash embedder's unrelated texts sit near 0.
    pub fn floor(&self) -> f64 {
        match self {
            Self::Bge(_) => 0.65,
            Self::Hash => 0.35,
        }
    }

    /// Embeds documents. Blocking: call it from `spawn_blocking`.
    pub fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        match self {
            Self::Bge(m) => m.embed(texts),
            Self::Hash => Ok(texts.iter().map(|t| hash_embed(t)).collect()),
        }
    }

    /// Embeds a search query, with bge's retrieval prefix.
    pub fn embed_query(&self, q: &str) -> Result<Vec<f32>> {
        let text = match self {
            Self::Bge(_) => format!("{QUERY_PREFIX}{q}"),
            Self::Hash => q.to_owned(),
        };
        Ok(self.embed(&[text])?.pop().unwrap_or_default())
    }

    /// Cuts `text` to what the model reads, so the hash of what was embedded is stable.
    pub fn truncate(&self, text: &str) -> String {
        match self {
            Self::Bge(m) => match m.tokenizer.encode(text, false) {
                Ok(enc) => {
                    let end = enc
                        .get_offsets()
                        .get(MAX_TOKENS - 2)
                        .map_or(text.len(), |(_, e)| *e);
                    text[..end].to_owned()
                }
                Err(_) => text.to_owned(),
            },
            // Roughly the same budget in words.
            Self::Hash => text
                .split_whitespace()
                .take(MAX_TOKENS)
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

impl BgeModel {
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let enc = self
            .tokenizer
            .encode_batch(texts.to_vec(), true)
            .map_err(model_error)?;
        let tensor = |rows: Vec<&[u32]>| -> Result<Tensor> {
            let rows: Vec<Tensor> = rows
                .into_iter()
                .map(|r| Tensor::new(r, &self.device))
                .collect::<Result<_, _>>()
                .map_err(model_error)?;
            Tensor::stack(&rows, 0).map_err(model_error)
        };
        let ids = tensor(enc.iter().map(|e| e.get_ids()).collect())?;
        let mask = tensor(enc.iter().map(|e| e.get_attention_mask()).collect())?;
        let types = ids.zeros_like().map_err(model_error)?;
        let out = self
            .model
            .forward(&ids, &types, Some(&mask))
            .map_err(model_error)?;
        // CLS pooling, then L2 normalization.
        let cls = out.i((.., 0)).map_err(model_error)?;
        let norm = cls
            .sqr()
            .and_then(|s| s.sum_keepdim(1))
            .and_then(|s| s.sqrt())
            .map_err(model_error)?;
        cls.broadcast_div(&norm)
            .and_then(|v| v.to_vec2::<f32>())
            .map_err(model_error)
    }
}

/// The test embedder: lowercase words hashed into signed buckets, normalized.
fn hash_embed(text: &str) -> Vec<f32> {
    let mut v = vec![0f32; DIM];
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let h = Sha256::digest(word.to_lowercase().as_bytes());
        let bucket = usize::from(u16::from_le_bytes([h[0], h[1]])) % DIM;
        v[bucket] += if h[2] & 1 == 0 { 1.0 } else { -1.0 };
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 {
        v[0] = 1.0;
        return v;
    }
    v.iter().map(|x| x / norm).collect()
}

/// A vector as pgvector's text input, bound with a `::vector` cast.
pub fn literal(v: &[f32]) -> String {
    let parts: Vec<String> = v.iter().map(f32::to_string).collect();
    format!("[{}]", parts.join(","))
}
