//! A program's two outputs as one run of bytes, so that how much has arrived is one number.
//!
//! Each piece is a byte that names the stream, 1 for stdout and 2 for stderr, then its length in
//! four bytes, the largest first, then the piece.

use zeno_lua::host::OutputStream;

const HEADER_BYTES: usize = 5;

pub(super) fn write(to: &mut impl Extend<u8>, stream: OutputStream, piece: &[u8]) {
    let length = u32::try_from(piece.len()).expect("a piece is one read of a pipe");
    let name = match stream {
        OutputStream::Stdout => 1,
        OutputStream::Stderr => 2,
    };
    to.extend(std::iter::once(name).chain(length.to_be_bytes()));
    to.extend(piece.iter().copied());
}

/// Reads what [`write`] wrote, however it was cut up on the way.
#[derive(Debug, Default)]
pub(super) struct Pieces {
    header: Vec<u8>,
    /// The piece being read: its stream, and how much of it is still to come.
    piece: Option<(OutputStream, usize)>,
}

impl Pieces {
    /// Err when the bytes are not such pieces.
    pub(super) fn read(
        &mut self,
        mut bytes: &[u8],
        mut each: impl FnMut(OutputStream, &[u8]),
    ) -> Result<(), ()> {
        while !bytes.is_empty() {
            if let Some((stream, left)) = &mut self.piece {
                let (piece, after) = bytes.split_at((*left).min(bytes.len()));
                each(*stream, piece);
                *left -= piece.len();
                if *left == 0 {
                    self.piece = None;
                }
                bytes = after;
                continue;
            }
            let (header, after) =
                bytes.split_at((HEADER_BYTES - self.header.len()).min(bytes.len()));
            self.header.extend(header);
            bytes = after;
            if let [name, a, b, c, d] = *self.header {
                let stream = match name {
                    1 => OutputStream::Stdout,
                    2 => OutputStream::Stderr,
                    _ => return Err(()),
                };
                self.header.clear();
                let length = u32::from_be_bytes([a, b, c, d]) as usize;
                self.piece = (length > 0).then_some((stream, length));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_come_out_as_they_went_in_wherever_they_are_cut() {
        let mut bytes = Vec::new();
        write(&mut bytes, OutputStream::Stdout, b"one\n");
        write(&mut bytes, OutputStream::Stderr, b"");
        write(&mut bytes, OutputStream::Stderr, b"two");
        write(&mut bytes, OutputStream::Stdout, b"three");
        for size in 1..=bytes.len() {
            let mut pieces = Pieces::default();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            for part in bytes.chunks(size) {
                pieces
                    .read(part, |stream, piece| match stream {
                        OutputStream::Stdout => out.extend_from_slice(piece),
                        OutputStream::Stderr => err.extend_from_slice(piece),
                    })
                    .unwrap();
            }
            assert_eq!((&out[..], &err[..]), (&b"one\nthree"[..], &b"two"[..]), "cut by {size}");
        }
        assert!(Pieces::default().read(&[3, 0, 0, 0, 1], |_, _| {}).is_err());
    }
}
