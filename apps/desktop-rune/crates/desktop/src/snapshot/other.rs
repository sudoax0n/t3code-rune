use super::Picture;

pub fn available() -> bool {
    false
}

pub fn capture(_: bool) -> Result<Picture, String> {
    Err("The active window is not available for capture.".into())
}
