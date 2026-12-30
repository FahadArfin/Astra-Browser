//! Prepare a URL-only reverse image search without contacting the provider.
use model::navigation;
use url::Url;

const MAX_IMAGE_URL_BYTES: usize = 4096;
const TINEYE: &str = "https://tineye.com/search/";

pub fn is_public_image_url(raw: &str) -> bool {
    PublicImage::parse(raw).is_some()
}

pub struct PublicImage(Url);

impl PublicImage {
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.len() > MAX_IMAGE_URL_BYTES || raw.contains('\\') {
            return None;
        }
        let mut url = navigation::storable_url(raw)?;
        if !url.host().is_some_and(navigation::is_public_host) {
            return None;
        }
        // Fragments are for the browser, not the image resource.
        url.set_fragment(None);
        (url.as_str().len() <= MAX_IMAGE_URL_BYTES).then_some(Self(url))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub fn tineye_destination(&self) -> String {
        Url::parse_with_params(TINEYE, [("url", self.as_str())])
            .expect("constant TinEye search URL")
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_only_the_approved_image_url_as_one_provider_parameter() {
        let image = PublicImage::parse("https://cdn.example.com/p%20ic?size=20&crop=a%2Bb#part")
            .expect("public image");
        let request = Url::parse(&image.tineye_destination()).unwrap();
        assert_eq!(request.scheme(), "https");
        assert_eq!(request.host_str(), Some("tineye.com"));
        assert_eq!(request.path(), "/search/");
        let mut parameters = request.query_pairs();
        let (name, value) = parameters.next().expect("image URL parameter");
        assert_eq!(name, "url");
        assert_eq!(value, "https://cdn.example.com/p%20ic?size=20&crop=a%2Bb");
        assert!(parameters.next().is_none());
    }

    #[test]
    fn rejects_local_embedded_and_credential_bearing_urls() {
        for raw in [
            "file:///C:/photo.png",
            "data:image/png;base64,abcd",
            "blob:https://example.com/id",
            "https://localhost./photo.png",
            "https://printer/photo.png",
            "https://gallery.home.arpa/photo.png",
            "https://nas.local/photo.png",
            "https://io.github.fahadarfin.astrabrowser/photo.png",
            "http://0x7f000001/photo.png",
            "http://10.1.2.3/photo.png",
            "https://[::ffff:192.168.0.1]/photo.png",
            "https://user:secret@cdn.example.com/photo.png",
            "https://cdn.example.com/photo.png?X-Amz-Signature=secret",
            "https://cdn.example.com/photo.png?%74oken=secret",
            "https://cdn.example.com/photo.png#access_token=secret",
        ] {
            assert!(!is_public_image_url(raw), "accepted {raw}");
        }
        assert!(!is_public_image_url(&format!(
            "https://cdn.example.com/{}",
            "a".repeat(MAX_IMAGE_URL_BYTES)
        )));
        assert!(is_public_image_url("http://cdn.example.com/photo.png"));
    }
}
