//! Read bounded scalar GGUF metadata before tokenizer arrays, without loading weights.
use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, Read},
    path::Path,
};

#[derive(Clone)]
pub(super) struct Layout {
    pub layers: u64,
    pub context: Option<u64>,
    per_layer: u64,
}
impl Layout {
    pub fn bytes(&self, context: u32, kind: &str) -> Option<u64> {
        let bytes_per_block = match kind {
            "f16" | "bf16" => 64,
            "f32" => 128,
            "q8_0" => 34,
            "q4_0" | "iq4_nl" => 18,
            "q4_1" => 20,
            "q5_0" => 22,
            "q5_1" => 24,
            "f8_e4m3" => 32,
            _ => return None,
        };
        self.layers
            .checked_mul(self.per_layer)?
            .checked_mul(context as u64)?
            .div_ceil(32)
            .checked_mul(bytes_per_block)
    }
}
fn int(r: &mut impl Read, n: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b[..n]).ok()?;
    Some(u64::from_le_bytes(b))
}
fn string(r: &mut impl Read) -> Option<String> {
    let n = int(r, 8)?;
    if n > 65536 {
        return None;
    }
    let mut v = vec![0; n as usize];
    r.read_exact(&mut v).ok()?;
    String::from_utf8(v).ok()
}
pub(super) fn read(p: &Path) -> Option<Layout> {
    let mut r = BufReader::new(File::open(p).ok()?).take(1024 * 1024);
    if int(&mut r, 4)? != u32::from_le_bytes(*b"GGUF") as u64 {
        return None;
    }
    int(&mut r, 4)?;
    int(&mut r, 8)?;
    let mut values = HashMap::new();
    let mut arch = String::new();
    for _ in 0..int(&mut r, 8)?.min(512) {
        let key = string(&mut r)?;
        match int(&mut r, 4)? {
            4 => {
                values.insert(key, int(&mut r, 4)?);
            }
            8 => {
                let s = string(&mut r)?;
                if key == "general.architecture" {
                    arch = s;
                }
            }
            0 | 1 | 7 => {
                int(&mut r, 1)?;
            }
            2 | 3 => {
                int(&mut r, 2)?;
            }
            5 | 6 => {
                int(&mut r, 4)?;
            }
            10..=12 => {
                int(&mut r, 8)?;
            }
            _ => break,
        }
    }
    infer(&arch, &values)
}
fn infer(arch: &str, values: &HashMap<String, u64>) -> Option<Layout> {
    let get = |name: &str| {
        values
            .get(&format!("{arch}.{name}"))
            .copied()
            .filter(|&n| n > 0)
    };
    let blocks = get("block_count")?;
    let stride = get("full_attention_interval")
        .or_else(|| get("attention.full_attention_interval"))
        .unwrap_or(if arch.starts_with("qwen4") { 4 } else { 1 });
    let kv = get("attention.head_count_kv")?;
    let k = get("attention.key_length")
        .or_else(|| get("embedding_length")?.checked_div(get("attention.head_count")?))?;
    let v = get("attention.value_length").unwrap_or(k);
    let layers = blocks / stride;
    if layers == 0 || k == 0 || blocks > 4096 {
        return None;
    }
    Some(Layout {
        layers,
        context: get("context_length"),
        per_layer: kv.checked_mul(k.checked_add(v)?)?,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grouped_attention_accounts_for_stride_and_cache_quantization() {
        let mut kv = HashMap::from([
            ("qwen4moe.block_count".into(), 40),
            ("qwen4moe.attention.head_count_kv".into(), 4),
            ("qwen4moe.attention.key_length".into(), 128),
        ]);
        let layout = infer("qwen4moe", &kv).unwrap();
        assert_eq!(layout.bytes(131072, "f16"), Some(2684354560));
        kv.insert("qwen4moe.full_attention_interval".into(), 2);
        assert_eq!(
            infer("qwen4moe", &kv).unwrap().bytes(131072, "q8_0"),
            Some(2852126720)
        );
    }
}
