//! A small `multipart/form-data` encoder (RFC 7578) for audio uploads, so request bodies can be
//! built and checked in tests without a network.

pub struct Multipart {
    boundary: String,
    body: Vec<u8>,
}

impl Multipart {
    /// A random boundary.
    pub fn new() -> Self {
        Self::with_boundary(&format!("kiku-{}", uuid::Uuid::new_v4().simple()))
    }

    pub fn with_boundary(boundary: &str) -> Self {
        Self { boundary: boundary.to_string(), body: Vec::new() }
    }

    fn head(&mut self, disposition: &str) {
        self.body.extend_from_slice(format!("--{}\r\nContent-Disposition: form-data; {disposition}\r\n", self.boundary).as_bytes());
    }

    /// A text field. Names are fixed identifiers; values are UTF-8.
    pub fn text(mut self, name: &str, value: &str) -> Self {
        self.head(&format!("name=\"{}\"", escape(name)));
        self.body.extend_from_slice(b"\r\n");
        self.body.extend_from_slice(value.as_bytes());
        self.body.extend_from_slice(b"\r\n");
        self
    }

    pub fn file(mut self, name: &str, file_name: &str, content_type: &str, bytes: &[u8]) -> Self {
        self.head(&format!("name=\"{}\"; filename=\"{}\"", escape(name), escape(file_name)));
        self.body.extend_from_slice(format!("Content-Type: {content_type}\r\n\r\n").as_bytes());
        self.body.extend_from_slice(bytes);
        self.body.extend_from_slice(b"\r\n");
        self
    }

    /// `(content type with boundary, body)`.
    pub fn finish(mut self) -> (String, Vec<u8>) {
        self.body.extend_from_slice(format!("--{}--\r\n", self.boundary).as_bytes());
        (format!("multipart/form-data; boundary={}", self.boundary), self.body)
    }
}

impl Default for Multipart {
    fn default() -> Self {
        Self::new()
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_text_and_file_parts() {
        let (ct, body) = Multipart::with_boundary("B").text("model", "m").file("file", "a.wav", "audio/wav", b"RIFF").finish();
        assert_eq!(ct, "multipart/form-data; boundary=B");
        assert_eq!(
            String::from_utf8(body).unwrap(),
            "--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nm\r\n\
             --B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF\r\n--B--\r\n"
        );
        assert!(Multipart::new().finish().0.starts_with("multipart/form-data; boundary=kiku-"));
    }
}
