//! The XML API of Cloud Storage: the URLs of a bucket, and reading a page of a listing.

use anyhow::{Context, anyhow};

use crate::error::Traced;
use crate::name::BucketName;
use crate::provider::{Listed, Page, PageToken};

/// The host of the XML API.
const ENDPOINT: &str = "https://storage.googleapis.com";

/// The URL of the object `name` in `bucket`. The slashes of the name stay, and whatever else a
/// URL path cannot hold as it is, a space say, is escaped.
pub(super) fn object_url(bucket: &BucketName, name: &str) -> String {
    format!("{ENDPOINT}/{bucket}/{}", percent_encode(name, "/"))
}

/// The URL of one page of the names in `bucket` that start with `prefix`, after the page whose
/// continuation token was `after`.
pub(super) fn list_url(bucket: &BucketName, prefix: &str, after: Option<&PageToken>) -> String {
    let mut url = format!(
        "{ENDPOINT}/{bucket}?list-type=2&prefix={}",
        percent_encode(prefix, "")
    );
    if let Some(after) = after {
        url.push_str("&continuation-token=");
        url.push_str(&percent_encode(after.as_str(), ""));
    }
    url
}

/// Reads a page of the answer the XML API gives to `?list-type=2`.
///
/// The answer is a `ListBucketResult` with a `Contents` element per object, whose `Key` is the
/// name of the object and whose `Size` is its size in bytes, and a `NextContinuationToken` when
/// `IsTruncated` is true. Only those elements are read.
pub(super) fn parse_page(xml: &str) -> Result<Page, Traced> {
    if !xml.contains("<ListBucketResult") {
        return Err(anyhow!("the answer to a listing is not a ListBucketResult").into());
    }
    let objects = elements(xml, "Contents")
        .into_iter()
        .map(listed)
        .collect::<Result<_, Traced>>()?;
    let truncated = elements(xml, "IsTruncated").first().copied() == Some("true");
    let next = if truncated {
        let token = elements(xml, "NextContinuationToken")
            .first()
            .copied()
            .context("the listing says it goes on, but gives no token for the next page")?;
        Some(PageToken::new(unescape(token)))
    } else {
        None
    };
    Ok(Page { objects, next })
}

/// Reads the object that `contents`, the text of one `Contents` element, describes.
fn listed(contents: &str) -> Result<Listed, Traced> {
    let (Some(name), Some(size)) = (
        elements(contents, "Key").first().copied(),
        elements(contents, "Size").first().copied(),
    ) else {
        return Err(anyhow!("an object in the listing has no Key or no Size").into());
    };
    let size = size
        .parse()
        .with_context(|| format!("the size of {name} in the listing"))?;
    Ok(Listed {
        name: unescape(name),
        size,
    })
}

/// The text between every `<tag>` and the `</tag>` after it in `xml`, in order.
fn elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut found = Vec::new();
    let mut rest = xml;
    while let Some((_, after)) = rest.split_once(&open) {
        let Some((text, after)) = after.split_once(&close) else {
            break;
        };
        found.push(text);
        rest = after;
    }
    found
}

/// Replaces the five named entities of XML.
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Escapes everything but the characters RFC 3986 leaves unreserved and those in `keep`.
fn percent_encode(text: &str, keep: &str) -> String {
    let stays = |byte: u8| {
        byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~')
            || keep.as_bytes().contains(&byte)
    };
    text.bytes()
        .map(|byte| match byte {
            byte if stays(byte) => char::from(byte).to_string(),
            byte => format!("%{byte:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod test {
    use anyhow::{Context, Result};

    use super::{list_url, object_url, parse_page};
    use crate::name::BucketName;
    use crate::provider::{Listed, Page, PageToken};

    #[test]
    fn urls() -> Result<()> {
        let bucket = BucketName::new("example-bucket")?;
        assert_eq!(
            object_url(&bucket, "objects/sha256/4a/4a7e"),
            "https://storage.googleapis.com/example-bucket/objects/sha256/4a/4a7e"
        );
        assert_eq!(
            object_url(&bucket, "scans/page 1?#.png"),
            "https://storage.googleapis.com/example-bucket/scans/page%201%3F%23.png"
        );
        assert_eq!(
            list_url(&bucket, "listings/sha256/0a/", None),
            "https://storage.googleapis.com/example-bucket?list-type=2&prefix=listings%2Fsha256%2F0a%2F"
        );
        let after = PageToken::new("Cg+x/y==".to_owned());
        assert_eq!(
            list_url(&bucket, "objects/", Some(&after)),
            "https://storage.googleapis.com/example-bucket?list-type=2&prefix=objects%2F&continuation-token=Cg%2Bx%2Fy%3D%3D"
        );
        Ok(())
    }

    fn listed(name: &str, size: u64) -> Listed {
        Listed {
            name: name.to_owned(),
            size,
        }
    }

    fn page(xml: &str) -> Result<Page> {
        parse_page(xml).map_err(|traced| traced.error)
    }

    /// A page as Cloud Storage writes it, trimmed.
    #[test]
    fn list_pages() -> Result<()> {
        let truncated = r#"<?xml version='1.0' encoding='UTF-8'?><ListBucketResult xmlns="http://doc.s3.amazonaws.com/2006-03-01"><Name>example-bucket</Name><Prefix>objects/sha256/4a/</Prefix><KeyCount>2</KeyCount><MaxKeys>1000</MaxKeys><IsTruncated>true</IsTruncated><NextContinuationToken>Cg&amp;x==</NextContinuationToken><Contents><Key>objects/sha256/4a/4a01</Key><Generation>1</Generation><Size>12</Size></Contents><Contents><Key>objects/sha256/4a/4a02</Key><Size>7</Size></Contents></ListBucketResult>"#;
        assert_eq!(
            page(truncated)?,
            Page {
                objects: vec![
                    listed("objects/sha256/4a/4a01", 12),
                    listed("objects/sha256/4a/4a02", 7)
                ],
                next: Some(PageToken::new("Cg&x==".to_owned())),
            }
        );
        let last = r"<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>";
        assert_eq!(
            page(last)?,
            Page {
                objects: Vec::new(),
                next: None
            }
        );
        let broken = r"<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>";
        assert!(page(broken).is_err());
        let size_first = r"<ListBucketResult><Contents><Size>9</Size><Generation>1</Generation><Key>objects/sha256/4a/4a03</Key></Contents></ListBucketResult>";
        assert_eq!(
            page(size_first)?.objects,
            [listed("objects/sha256/4a/4a03", 9)]
        );
        let sizeless = r"<ListBucketResult><Contents><Key>objects/sha256/4a/4a01</Key></Contents></ListBucketResult>";
        assert!(page(sizeless).is_err());
        let error = r"<Error><Code>AccessDenied</Code></Error>";
        let message = format!("{:#}", page(error).err().context("it parsed")?);
        assert!(message.contains("ListBucketResult"), "{message}");
        Ok(())
    }
}
