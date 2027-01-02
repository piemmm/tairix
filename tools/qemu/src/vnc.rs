//! Reading a guest's screen through QEMU's VNC server: the one way to see a
//! screen OpenGL draws, which the monitor's `screendump` finds no surface of.
//!
//! The client half of RFC 6143's version 3.8, as far as one whole picture in
//! the raw encoding takes it.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

use crate::qmp::ANSWER_WITHIN;
use crate::screendump::{Image, MAX_PIXELS};

/// The one version of the protocol spoken.
const VERSION: &[u8; 12] = b"RFB 003.008\n";

/// The security type of a server that asks for none.
const NO_SECURITY: u8 = 1;

/// The messages this client sends.
const SET_PIXEL_FORMAT: u8 = 0;
const SET_ENCODINGS: u8 = 2;
const UPDATE_REQUEST: u8 = 3;

/// The messages a server sends one that asked for true colour.
const UPDATE: u8 = 0;
const BELL: u8 = 2;
const CUT_TEXT: u8 = 3;

/// Four bytes a pixel, little-endian, its red, green and blue the first three.
const PIXEL_FORMAT: [u8; 16] = [32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0];

/// The encoding that is each pixel in turn, which every server has.
const RAW: i32 = 0;

/// What the VNC server listening at `path` shows, all of it, no older than the
/// asking.
pub(crate) fn screen(path: &Path) -> io::Result<Image> {
    let mut stream = UnixStream::connect(path)?;
    crate::bound_reads(&stream, ANSWER_WITHIN)?;
    picture(&mut stream)
}

/// The whole picture of the server at the other end of `stream`.
fn picture(stream: &mut (impl Read + Write)) -> io::Result<Image> {
    let version: [u8; 12] = bytes(stream)?;
    if &version != VERSION {
        return Err(malformed("not a VNC server speaking version 3.8"));
    }
    stream.write_all(VERSION)?;
    let [offered] = bytes(stream)?;
    let mut types = vec![0; usize::from(offered)];
    stream.read_exact(&mut types)?;
    if !types.contains(&NO_SECURITY) {
        return Err(malformed("the VNC server asks for a password"));
    }
    stream.write_all(&[NO_SECURITY])?;
    if u32::from_be_bytes(bytes(stream)?) != 0 {
        return Err(malformed("the VNC server refused the connection"));
    }
    // Shared with whoever else looks on.
    stream.write_all(&[1])?;
    let [w0, w1, h0, h1] = bytes(stream)?;
    let (width, height) = (u16::from_be_bytes([w0, w1]), u16::from_be_bytes([h0, h1]));
    let _own_format: [u8; 16] = bytes(stream)?;
    let name = u32::from_be_bytes(bytes(stream)?);
    skip(stream, name)?;

    let mut asked = vec![SET_PIXEL_FORMAT, 0, 0, 0];
    asked.extend(PIXEL_FORMAT);
    asked.extend([SET_ENCODINGS, 0, 0, 1]);
    asked.extend(RAW.to_be_bytes());
    // Whole, not what changed since a last one.
    asked.extend([UPDATE_REQUEST, 0, 0, 0, 0, 0]);
    asked.extend([w0, w1, h0, h1]);
    stream.write_all(&asked)?;

    let mut view = View::new((width.into(), height.into()))?;
    while view.wanted > 0 {
        match bytes(stream)? {
            [UPDATE] => {
                let [_, r0, r1] = bytes(stream)?;
                for _ in 0..u16::from_be_bytes([r0, r1]) {
                    view.rectangle(stream)?;
                }
            }
            [BELL] => {}
            [CUT_TEXT] => {
                let [_, _, _, l0, l1, l2, l3] = bytes(stream)?;
                skip(stream, u32::from_be_bytes([l0, l1, l2, l3]))?;
            }
            [other] => return Err(malformed(&format!("an unasked-for message {other}"))),
        }
    }
    Ok(view.image)
}

/// A picture as its rectangles arrive.
struct View {
    image: Image,
    /// Which of its pixels have, and how many have not.
    held: Vec<bool>,
    wanted: usize,
}

impl View {
    fn new((width, height): (u32, u32)) -> io::Result<Self> {
        let pixels = u64::from(width) * u64::from(height);
        if pixels == 0 || pixels > MAX_PIXELS {
            return Err(malformed(&format!("a screen of {width}x{height}")));
        }
        let wanted = usize::try_from(pixels).map_err(|_| malformed("a screen too large"))?;
        Ok(Self {
            image: Image {
                width,
                height,
                pixels: vec![0; wanted * 3],
            },
            held: vec![false; wanted],
            wanted,
        })
    }

    /// Take the next rectangle of an update from `stream`.
    fn rectangle(&mut self, stream: &mut impl Read) -> io::Result<()> {
        let header: [u8; 12] = bytes(stream)?;
        let field = |at: usize| usize::from(u16::from_be_bytes([header[at], header[at + 1]]));
        let (left, top, width, height) = (field(0), field(2), field(4), field(6));
        let encoding = i32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        let (across, down) = (self.image.width as usize, self.image.height as usize);
        if encoding != RAW || left + width > across || top + height > down {
            return Err(malformed(&format!(
                "a rectangle of {width}x{height} at ({left}, {top}) in encoding {encoding}"
            )));
        }
        let mut row = vec![0; width * 4];
        for y in top..top + height {
            stream.read_exact(&mut row)?;
            for (x, pixel) in (left..).zip(row.as_chunks::<4>().0) {
                let at = y * across + x;
                self.image.pixels[at * 3..][..3].copy_from_slice(&pixel[..3]);
                self.wanted -= usize::from(!self.held[at]);
                self.held[at] = true;
            }
        }
        Ok(())
    }
}

/// The next `N` bytes of `stream`.
fn bytes<const N: usize>(stream: &mut impl Read) -> io::Result<[u8; N]> {
    let mut held = [0; N];
    stream.read_exact(&mut held)?;
    Ok(held)
}

/// Pass over the next `count` bytes of `stream`.
fn skip(stream: &mut impl Read, count: u32) -> io::Result<()> {
    let passed = io::copy(&mut stream.take(count.into()), &mut io::sink())?;
    if passed < count.into() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

fn malformed(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A server's half of the conversation, and what it was sent.
    struct Server {
        says: io::Cursor<Vec<u8>>,
        heard: Vec<u8>,
    }

    impl Read for Server {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            self.says.read(into)
        }
    }

    impl Write for Server {
        fn write(&mut self, from: &[u8]) -> io::Result<usize> {
            self.heard.write(from)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What a server of a 3x2 screen that lets anyone look says, `updates` last.
    fn saying(updates: &[u8]) -> Vec<u8> {
        let mut says = VERSION.to_vec();
        says.extend([2, 2, NO_SECURITY]);
        says.extend([0, 0, 0, 0]);
        says.extend([0, 3, 0, 2]);
        says.extend([0; 16]);
        says.extend([0, 0, 0, 4]);
        says.extend(b"QEMU");
        says.extend(updates);
        says
    }

    /// The same server.
    fn server(updates: &[u8]) -> Server {
        Server {
            says: io::Cursor::new(saying(updates)),
            heard: Vec::new(),
        }
    }

    /// All that a server of a 3x2 screen says, its every pixel `shade`.
    pub(crate) fn all_of(shade: [u8; 3]) -> Vec<u8> {
        saying(&[vec![UPDATE, 0, 0, 1], rectangle([0, 0, 3, 2], shade)].concat())
    }

    /// The raw rectangle of `width`x`height` at `left`, `top` whose every pixel is
    /// `shade`, its fourth byte not of it.
    fn rectangle([left, top, width, height]: [u8; 4], shade: [u8; 3]) -> Vec<u8> {
        let mut said = vec![0, left, 0, top, 0, width, 0, height, 0, 0, 0, 0];
        for _ in 0..usize::from(width) * usize::from(height) {
            said.extend(shade);
            said.push(0xEE);
        }
        said
    }

    const RED: [u8; 3] = [255, 0, 0];
    const TEAL: [u8; 3] = [0, 128, 129];

    /// A screen arrives in whatever rectangles and updates its server sends it in, with
    /// what else it says passed over.
    #[test]
    fn a_whole_screen_is_put_together_from_its_updates() {
        let mut updates = vec![BELL, UPDATE, 0, 0, 1];
        updates.extend(rectangle([0, 0, 3, 1], RED));
        updates.extend([CUT_TEXT, 0, 0, 0, 0, 0, 0, 2]);
        updates.extend(b"hi");
        updates.extend([UPDATE, 0, 0, 2]);
        updates.extend(rectangle([0, 0, 1, 1], TEAL));
        updates.extend(rectangle([0, 1, 3, 1], TEAL));
        let mut server = server(&updates);
        let image = picture(&mut server).expect("a picture");
        assert_eq!((image.width, image.height), (3, 2));
        assert_eq!(image.pixels, [TEAL, RED, RED, TEAL, TEAL, TEAL].concat());

        let mut asked = VERSION.to_vec();
        asked.extend([NO_SECURITY, 1]);
        asked.extend([SET_PIXEL_FORMAT, 0, 0, 0]);
        asked.extend(PIXEL_FORMAT);
        asked.extend([SET_ENCODINGS, 0, 0, 1, 0, 0, 0, 0]);
        asked.extend([UPDATE_REQUEST, 0, 0, 0, 0, 0, 0, 3, 0, 2]);
        assert_eq!(server.heard, asked);
    }

    /// A server that shows less than a screen, or says anything else than was asked
    /// for, gives no picture.
    #[test]
    fn a_partial_or_foreign_answer_is_no_picture() {
        let update = |rectangle: Vec<u8>| [vec![UPDATE, 0, 0, 1], rectangle].concat();
        let refused = |updates: &[u8]| picture(&mut server(updates)).expect_err("refused").kind();
        let half = update(rectangle([0, 0, 3, 1], RED));
        assert_eq!(
            refused(&half),
            io::ErrorKind::UnexpectedEof,
            "half a screen"
        );
        let mut cut = update(rectangle([0, 0, 3, 2], RED));
        cut.pop();
        assert_eq!(refused(&cut), io::ErrorKind::UnexpectedEof, "a pixel short");
        let past = update(rectangle([1, 0, 3, 2], RED));
        assert_eq!(
            refused(&past),
            io::ErrorKind::InvalidData,
            "past the screen"
        );
        let mut packed = update(rectangle([0, 0, 3, 2], RED));
        packed[15] = 1;
        assert_eq!(
            refused(&packed),
            io::ErrorKind::InvalidData,
            "another encoding"
        );
        assert_eq!(refused(&[9]), io::ErrorKind::InvalidData, "another message");
    }

    /// A server of another protocol, one with a password, one that refuses, and one with
    /// no screen are each told apart from a screen.
    #[test]
    fn a_server_that_shows_no_one_its_screen_is_refused() {
        for (at, byte) in [(0, b'X'), (14, 5), (18, 1), (20, 0)] {
            let mut server = server(&[]);
            server.says.get_mut()[at] = byte;
            let refused = picture(&mut server).expect_err("refused");
            assert_eq!(refused.kind(), io::ErrorKind::InvalidData, "byte {at}");
        }
    }
}
