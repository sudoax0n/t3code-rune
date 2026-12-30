//! Pictures that programs show with the Kitty graphics protocol.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Once;

use crate::{Terminal, bytes, check, found, sys};

/// What the pictures of one screen may take in memory, decoded.
pub(crate) const ROOM: u64 = 64 << 20;

/// A part of a picture, and where it goes. All in device pixels, from the first cell's corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Image {
    pub id: u32,
    /// Another one whenever the picture's pixels are.
    pub generation: u64,
    pub under_text: bool,
    pub z: i32,
    /// Left, top, width and height. It may reach out of the screen.
    pub place: [i32; 4],
    /// Left, top, width and height within the picture.
    pub part: [u32; 4],
}

/// Straight RGBA, from the top left.
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The library keeps one decoder for the whole program, to be set before it does anything else.
pub(crate) fn read_png() {
    static SET: Once = Once::new();
    SET.call_once(|| {
        let option = sys::GHOSTTY_SYS_OPT_DECODE_PNG;
        // SAFETY: the function is of the type the option documents, and no terminal exists yet.
        check(unsafe { sys::ghostty_sys_set(option, on_png as *const c_void) });
    });
}

fn decode(data: &[u8]) -> Option<Bitmap> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let size = reader.output_buffer_size().filter(|size| *size as u64 <= ROOM)?;
    let mut pixels = vec![0; size];
    let info = reader.next_frame(&mut pixels).ok()?;
    pixels.truncate(info.buffer_size());
    let rgba = rgba(pixels, info.color_type.samples());
    Some(Bitmap { width: info.width, height: info.height, rgba })
}

/// From grey, grey with alpha, RGB or RGBA, told apart by their bytes per pixel.
fn rgba(pixels: Vec<u8>, samples: usize) -> Vec<u8> {
    let each = |pixel: &[u8]| match *pixel {
        [grey] => [grey, grey, grey, 255],
        [grey, alpha] => [grey, grey, grey, alpha],
        [r, g, b] => [r, g, b, 255],
        _ => [0; 4],
    };
    if samples == 4 { pixels } else { pixels.chunks_exact(samples).flat_map(each).collect() }
}

unsafe extern "C" fn on_png(
    _: *mut c_void,
    allocator: *const sys::GhosttyAllocator,
    data: *const u8,
    len: usize,
    out: *mut sys::GhosttySysImage,
) -> bool {
    // SAFETY: the library lends the file for the call, and takes over what its allocator gave.
    unsafe {
        let Some(image) = decode(bytes(sys::GhosttyString { ptr: data, len })) else {
            return false;
        };
        let room = sys::ghostty_alloc(allocator, image.rgba.len());
        if room.is_null() {
            return false;
        }
        room.copy_from_nonoverlapping(image.rgba.as_ptr(), image.rgba.len());
        let (width, height) = (image.width, image.height);
        *out = sys::GhosttySysImage { width, height, data: room, data_len: image.rgba.len() };
        true
    }
}

impl Terminal {
    /// The pictures on screen as of the last [`picture`](Self::picture), the lowest first.
    pub fn images(&self) -> Vec<Image> {
        let mut images = Vec::new();
        let (cell_width, cell_height) = self.cell();
        let mut iterator = null_mut();
        // SAFETY: the handles are live, and each value is of the type the data documents.
        unsafe {
            check(sys::ghostty_render_state_image_iterator_new(null(), &mut iterator));
            let state = self.picture.state;
            let list = sys::GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR;
            check(sys::ghostty_render_state_get(state, list, (&raw mut iterator).cast()));
            while sys::ghostty_render_state_image_iterator_next(iterator) {
                let get = |data| number(iterator, data, 0_u32);
                let signed = |data| number(iterator, data, 0_i32);
                if get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_PROTOCOL)
                    != sys::GHOSTTY_IMAGE_PROTOCOL_KITTY
                {
                    continue;
                }
                let left = signed(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_COL)
                    * cell_width as i32
                    + get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_X) as i32;
                let top = signed(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_ROW)
                    * cell_height as i32
                    + get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_Y) as i32;
                let layer = get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER);
                let generation = sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_GENERATION;
                images.push(Image {
                    id: get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID),
                    generation: number(iterator, generation, 0_u64),
                    under_text: layer != sys::GHOSTTY_IMAGE_LAYER_ABOVE_TEXT,
                    z: signed(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_Z),
                    place: [
                        left,
                        top,
                        get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_WIDTH) as i32,
                        get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_HEIGHT) as i32,
                    ],
                    part: [
                        get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_X),
                        get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_Y),
                        get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_WIDTH),
                        get(sys::GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_HEIGHT),
                    ],
                });
            }
            sys::ghostty_render_state_image_iterator_free(iterator);
        }
        images.sort_by_key(|image| (!image.under_text, image.z));
        images
    }

    /// A picture's pixels, which are worth keeping for as long as its generation is the same.
    pub fn bitmap(&self, id: u32) -> Option<Bitmap> {
        let storage = self.get(sys::GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, null_mut())?;
        // SAFETY: the storage and the image are borrowed from the terminal, which does not change
        // before this returns, and each value is of the type the data documents.
        unsafe {
            let image = sys::ghostty_kitty_graphics_image(storage, id);
            if image.is_null() {
                return None;
            }
            let get = |data| {
                let mut value = 0_u32;
                let out = (&raw mut value).cast();
                found(sys::ghostty_kitty_graphics_image_get(image, data, out)).map(|()| value)
            };
            let width = get(sys::GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH)?;
            let height = get(sys::GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT)?;
            let samples = match get(sys::GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT)? {
                sys::GHOSTTY_KITTY_IMAGE_FORMAT_GRAY => 1,
                sys::GHOSTTY_KITTY_IMAGE_FORMAT_GRAY_ALPHA => 2,
                sys::GHOSTTY_KITTY_IMAGE_FORMAT_RGB => 3,
                _ => 4,
            };
            let mut pixels = sys::GhosttyString { ptr: null(), len: 0 };
            let data = sys::GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS;
            let out = (&raw mut pixels).cast();
            found(sys::ghostty_kitty_graphics_image_get(image, data, out))?;
            Some(Bitmap { width, height, rgba: rgba(bytes(pixels).to_vec(), samples) })
        }
    }
}

/// # Safety
/// The iterator must be on an image, and `T` the type the data documents.
unsafe fn number<T>(
    iterator: sys::GhosttyRenderStateImageIterator,
    data: sys::GhosttyRenderStateImageData,
    mut value: T,
) -> T {
    let out = (&raw mut value).cast();
    check(unsafe { sys::ghostty_render_state_image_get(iterator, data, out) });
    value
}
