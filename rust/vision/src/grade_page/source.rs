//! Every pass grading one page sees the bytes approved at selection time.
//! Avoid holding a decoded full-size photo during remote calls.
use crate::{
    detector::PageOcr,
    ink,
    photos::{self, PhotoResult},
};
use image::RgbImage;
use serde_json::Value;
use std::{cell::OnceCell, path::Path};

pub(crate) struct Source<'a> {
    path: &'a Path,
    original: OnceCell<(photos::PhotoDigest, Vec<u8>)>,
    upright: OnceCell<RgbImage>,
}

impl<'a> Source<'a> {
    pub(crate) fn new(path: &'a Path) -> Self {
        Self {
            path,
            original: OnceCell::new(),
            upright: OnceCell::new(),
        }
    }

    fn snapshot(&self) -> PhotoResult<&(photos::PhotoDigest, Vec<u8>)> {
        if let Some(raw) = self.original.get() {
            return Ok(raw);
        }
        let raw = photos::snapshot(self.path)?;
        Ok(self.original.get_or_init(|| raw))
    }

    pub(super) fn bind(&self, expected: Option<&str>) -> PhotoResult<String> {
        let snapshot = match self.snapshot() {
            Ok(raw) => raw,
            Err(_) if expected.is_some() => return Err("GRADE_SOURCE_CHANGED".into()),
            Err(error) => return Err(error),
        };
        let digest = format!("{:x}", snapshot.0);
        if expected.is_some_and(|prior| prior != digest) {
            return Err("GRADE_SOURCE_CHANGED".into());
        }
        Ok(digest)
    }

    pub(super) fn decode(&self) -> PhotoResult<RgbImage> {
        photos::decode(&self.snapshot()?.1)
    }

    pub(super) fn reusable(&self, prior: &Value) -> PhotoResult<bool> {
        ink::can_reuse_with(prior, || {
            let raw = photos::decode_orientation(&self.snapshot()?.1, false)?;
            ink::detect(&photos::thumbnail(&raw, 1600))
        })
    }

    fn oriented(
        &self,
        read: impl FnOnce(&RgbImage) -> PhotoResult<RgbImage>,
    ) -> PhotoResult<&RgbImage> {
        if let Some(image) = self.upright.get() {
            return Ok(image);
        }
        let image = read(&self.decode()?)?;
        Ok(self.upright.get_or_init(|| image))
    }

    pub(crate) fn upright(&self, ocr: &mut PageOcr) -> PhotoResult<&RgbImage> {
        self.oriented(|page| {
            let (_, image) = ocr.upright(page)?;
            Ok(photos::thumbnail(&image, 2048))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    #[test]
    fn fs_vision_057_grade_reuses_only_the_approved_photo_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("page.bmp");
        let a = RgbImage::from_pixel(32, 16, Rgb([32, 51, 49]));
        let b = RgbImage::from_pixel(32, 16, Rgb([90, 11, 48]));
        a.save(&p).unwrap();
        let len = p.metadata().unwrap().len();
        let expected = crate::checked_papers::fingerprint(&p).unwrap();
        let first = Source::new(&p);
        assert_eq!(first.bind(Some(&expected)).unwrap(), expected);
        b.save(&p).unwrap();
        assert_eq!(len, p.metadata().unwrap().len());
        assert_eq!(first.decode().unwrap(), a);
        assert!(first.oriented(|_| Err("temporary".into())).is_err());
        let one = first.oriented(|image| Ok(image.clone())).unwrap();
        let two = first.oriented(|_| panic!("repeated rotation")).unwrap();
        assert!(std::ptr::eq(one, two));
        assert_eq!(two, &a);
        let second = Source::new(&p);
        assert_eq!(
            second.bind(Some(&expected)).unwrap_err().to_string(),
            "GRADE_SOURCE_CHANGED"
        );
        assert_ne!(second.bind(None).unwrap(), expected);
        assert_eq!(second.decode().unwrap(), b);
        assert!(crate::grade_page::retryable("GRADE_SOURCE_CHANGED"));
        std::fs::rename(&p, dir.path().join("in-use.bmp")).unwrap();
        let unavailable = Source::new(&p);
        assert_eq!(
            unavailable.bind(Some(&expected)).unwrap_err().to_string(),
            "GRADE_SOURCE_CHANGED"
        );
        assert_ne!(
            unavailable.bind(None).unwrap_err().to_string(),
            "GRADE_SOURCE_CHANGED"
        );
    }
}
