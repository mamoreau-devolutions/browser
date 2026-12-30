//! Headless embedder helpers for hosting Untitled Browser inside external shells (such as an RDP
//! browser server) without depending on the desktop GUI crate.

use std::io::{self, Write};

use flate2::write::ZlibEncoder;
use flate2::Compression;

pub use {dom, js, net, paint, wurl};

use crate::{Engine, LoadState};

/// Semantic cursor hint reported for a viewport device-pixel coordinate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorHint {
    Default,
    Pointer,
    Text,
}

impl Engine {
    /// Returns a semantic cursor shape for viewport device-pixel `(x, y)` based on the hit DOM node.
    pub fn cursor_at(&self, x: f32, y: f32) -> CursorHint {
        if self.link_at(x, y).is_some() {
            return CursorHint::Pointer;
        }
        let Some(node) = self.mouse_target(x, y) else {
            return CursorHint::Default;
        };
        let LoadState::Loaded { doc: Some(doc), .. } = &self.state else {
            return CursorHint::Default;
        };
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let dom::NodeData::Element(el) = &doc.get(id).data {
                match el.tag.as_str() {
                    "button" | "select" | "summary" | "label" => return CursorHint::Pointer,
                    "textarea" => return CursorHint::Text,
                    "input" => {
                        let ty = el.attrs.get("type").map(|s| s.to_ascii_lowercase());
                        return match ty.as_deref() {
                            Some("button" | "submit" | "reset" | "checkbox" | "radio" | "file" | "range" | "color") => {
                                CursorHint::Pointer
                            }
                            _ => CursorHint::Text,
                        };
                    }
                    _ => {
                        if el
                            .attrs
                            .get("contenteditable")
                            .is_some_and(|v| !v.eq_ignore_ascii_case("false"))
                        {
                            return CursorHint::Text;
                        }
                    }
                }
            }
            cur = doc.get(id).parent;
        }
        CursorHint::Default
    }

    /// Returns the resolved image URL if viewport device-pixel `(x, y)` hits an `<img>` element.
    pub fn image_at(&self, x: f32, y: f32) -> Option<String> {
        let node = self.mouse_target(x, y)?;
        let LoadState::Loaded {
            doc: Some(doc),
            url: page_url,
            ..
        } = &self.state
        else {
            return None;
        };
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let dom::NodeData::Element(el) = &doc.get(id).data {
                if el.tag == "img" {
                    if let Some(src) = el.attrs.get("src").map(|s| s.trim()).filter(|s| !s.is_empty()) {
                        return crate::resources::resolve_url(page_url, src);
                    }
                }
            }
            cur = doc.get(id).parent;
        }
        None
    }

    /// Returns whether viewport device-pixel `(x, y)` hits an editable text input or contenteditable element.
    pub fn is_editable_at(&self, x: f32, y: f32) -> bool {
        self.cursor_at(x, y) == CursorHint::Text
    }
}

/// Encodes one or more straight-alpha RGBA8 page rasters into a valid PDF 1.5 document using
/// Flate-compressed RGB image streams (alpha composited onto white).
pub fn write_rgba_pages_pdf(
    pages: &[(u32, u32, &[u8])],
    title: &str,
    out: &mut impl Write,
) -> io::Result<()> {
    struct Counter<W> {
        inner: W,
        written: usize,
    }
    impl<W: Write> Write for Counter<W> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = self.inner.write(buf)?;
            self.written += n;
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.inner.flush()
        }
    }

    let mut w = Counter {
        inner: out,
        written: 0,
    };
    w.write_all(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n")?;

    let mut offsets: Vec<usize> = vec![0]; // object 0 (free)
    let page_count = pages.len();
    let catalog_id = 1usize;
    let pages_id = 2usize;
    let info_id = 3usize;
    let first_page_id = 4usize;

    let mut page_ids = Vec::with_capacity(page_count);
    for i in 0..page_count {
        page_ids.push(first_page_id + i * 3);
    }

    // 1: Catalog
    offsets.push(w.written);
    write!(
        w,
        "{catalog_id} 0 obj\n<< /Type /Catalog /Pages {pages_id} 0 R >>\nendobj\n"
    )?;

    // 2: Pages
    offsets.push(w.written);
    write!(w, "{pages_id} 0 obj\n<< /Type /Pages /Kids [")?;
    for id in &page_ids {
        write!(w, " {id} 0 R")?;
    }
    write!(w, " ] /Count {page_count} >>\nendobj\n")?;

    // 3: Info
    let escaped_title = title
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)");
    offsets.push(w.written);
    write!(
        w,
        "{info_id} 0 obj\n<< /Title ({escaped_title}) /Producer (Untitled Browser) >>\nendobj\n"
    )?;

    for (i, &(pw, ph, rgba)) in pages.iter().enumerate() {
        let page_id = first_page_id + i * 3;
        let content_id = page_id + 1;
        let image_id = page_id + 2;

        let width_pt = (pw.max(1) as f64) * 72.0 / 96.0;
        let height_pt = (ph.max(1) as f64) * 72.0 / 96.0;

        let mut rgb = Vec::with_capacity((pw as usize) * (ph as usize) * 3);
        for px in rgba.as_chunks::<4>().0 {
            let a = u16::from(px[3]);
            let inv = 255 - a;
            rgb.push(((u16::from(px[0]) * a + 255 * inv) / 255) as u8);
            rgb.push(((u16::from(px[1]) * a + 255 * inv) / 255) as u8);
            rgb.push(((u16::from(px[2]) * a + 255 * inv) / 255) as u8);
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(&rgb)?;
        let compressed = encoder.finish()?;

        // Page object
        offsets.push(w.written);
        write!(
            w,
            "{page_id} 0 obj\n<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 {width_pt:.2} {height_pt:.2}] \
             /Resources << /XObject << /Im0 {image_id} 0 R >> >> /Contents {content_id} 0 R >>\nendobj\n"
        )?;

        // Content stream
        let content = format!("q {width_pt:.2} 0 0 {height_pt:.2} 0 0 cm /Im0 Do Q\n");
        offsets.push(w.written);
        write!(
            w,
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n{content}endstream\nendobj\n",
            content.len()
        )?;

        // Image XObject
        offsets.push(w.written);
        write!(
            w,
            "{image_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {pw} /Height {ph} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode /Length {} >>\nstream\n",
            compressed.len()
        )?;
        w.write_all(&compressed)?;
        w.write_all(b"\nendstream\nendobj\n")?;
    }

    let xref_offset = w.written;
    write!(w, "xref\n0 {}\n0000000000 65535 f \n", offsets.len())?;
    for offset in offsets.iter().skip(1) {
        writeln!(w, "{offset:010} 00000 n ")?;
    }
    write!(
        w,
        "trailer\n<< /Size {} /Root {catalog_id} 0 R /Info {info_id} 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        offsets.len()
    )?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_valid_pdf_header_and_trailer() {
        let rgba = vec![255u8; 4 * 4 * 4];
        let mut pdf = Vec::new();
        write_rgba_pages_pdf(&[(4, 4, &rgba)], "Test (Page)", &mut pdf).expect("pdf write");
        assert!(pdf.starts_with(b"%PDF-1.5\n"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Title (Test \\(Page\\))"));
    }

    #[test]
    fn proxy_and_accept_language_overrides_roundtrip() {
        net::set_accept_language(Some("fr-CA,fr;q=0.9".into()));
        net::set_accept_language(None);
        net::set_proxy(
            Some("http=proxy-a:3128;https=proxy-b:8443".into()),
            Some("localhost;*.internal.example".into()),
        );
        net::set_proxy(None, None);
    }
}
