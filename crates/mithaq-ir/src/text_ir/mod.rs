//! `mithaq-ir 1.0` Text IR printer and streaming batch encoder.

pub mod text_ir_core;
pub mod text_ir_gen;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub use text_ir_gen::{
    print_deed_expanded, print_text_batch, print_text_batch_item, print_text_design,
    print_text_envelope, LAYOUT_WRAP_BYTES, SHARE_MIN_BYTES, SHARE_MIN_USES,
};

use text_ir_core::{render_file, Frag, Interner};

/// Streaming `mithaq-ir 1.0` batch encoder.
///
/// Interns each `BatchItem` incrementally into a shared `Interner` so the caller can drop each
/// `BatchItem` immediately after `push`, then renders the shared definitions block + items once.
pub struct TextIrBatchEncoder {
    st: Interner,
    roots: Vec<Frag>,
}

impl Default for TextIrBatchEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl TextIrBatchEncoder {
    pub fn new() -> Self {
        Self {
            st: Interner::new(SHARE_MIN_BYTES, LAYOUT_WRAP_BYTES),
            roots: Vec::new(),
        }
    }

    pub fn push(&mut self, item: &crate::wire::BatchItem) {
        let frag = text_ir_gen::print_BatchItem_body(&mut self.st, item);
        self.roots.push(frag);
    }

    pub fn len(&self) -> usize {
        self.roots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    pub fn finish(&self, flat: bool) -> String {
        render_file(&self.st, &self.roots, !flat, SHARE_MIN_USES)
    }

    pub fn finish_to_path(&self, path: &Path, flat: bool) -> io::Result<()> {
        write_atomic(path, self.finish(flat).as_bytes())
    }
}

/// Write a slice of `BatchItem`s as a `mithaq-ir 1.0` `.deed` file atomically via `<path>.part`.
pub fn write_batch_file(path: &Path, items: &[crate::wire::BatchItem], flat: bool) -> io::Result<()> {
    let text = print_text_batch(items, flat);
    write_atomic(path, text.as_bytes())
}

fn part_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let part = part_path(path);
    fs::write(&part, bytes)?;
    fs::rename(&part, path)
}
