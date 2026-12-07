//! A PDF's title and first page, through PDFKit.

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSString, NSURL};
use objc2_pdf_kit::{PDFDocument, PDFDocumentTitleAttribute};
use std::path::Path;

pub(super) fn pdf_title_and_first_page(
    path: &Path,
) -> Result<(Option<String>, Option<String>), String> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    // SAFETY: a document is used only on this thread, and the title key is a
    // constant of the framework.
    unsafe {
        let document: Option<Retained<PDFDocument>> =
            PDFDocument::initWithURL(PDFDocument::alloc(), &url);
        let document = document.ok_or("It can't be read as a PDF.")?;
        let title = document
            .documentAttributes()
            .and_then(|attributes| {
                let key: &AnyObject = PDFDocumentTitleAttribute.as_ref();
                attributes.objectForKey(key)
            })
            .and_then(|title| title.downcast::<NSString>().ok())
            .map(|title| title.to_string());
        let text = document
            .pageAtIndex(0)
            .and_then(|page| page.string())
            .map(|text| text.to_string());
        Ok((title, text))
    }
}
