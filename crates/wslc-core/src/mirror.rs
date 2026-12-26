/// Outcome of applying a client-side Docker Hub mirror rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedImageRef {
    pub original: String,
    pub resolved: String,
    pub rewritten: bool,
}

/// Pure client-side Docker Hub image-reference rewriter.
///
/// Only unqualified images (`nginx:alpine`), Docker Hub namespaced images
/// (`bitnami/redis:7`), and explicit Docker Hub hosts (`docker.io`,
/// `index.docker.io`, `registry-1.docker.io`, `registry.hub.docker.com`) are
/// rewritten; non-Docker Hub registries are returned untouched.
pub struct RegistryMirror;

impl RegistryMirror {
    #[must_use]
    pub fn rewrite_image_ref(image: &str, mirror: Option<&str>) -> ResolvedImageRef {
        let Some(mirror_host) = mirror.and_then(normalize_mirror_host) else {
            return unchanged(image);
        };

        let trimmed_image = image.trim();
        if trimmed_image.is_empty() {
            return unchanged(image);
        }

        let resolved = match trimmed_image.split_once('/') {
            None => format!("{mirror_host}/library/{trimmed_image}"),
            Some((first, rest)) => {
                if !is_explicit_registry(first) {
                    format!("{mirror_host}/{trimmed_image}")
                } else if is_docker_hub_host(first) {
                    if rest.contains('/') {
                        format!("{mirror_host}/{rest}")
                    } else {
                        format!("{mirror_host}/library/{rest}")
                    }
                } else {
                    return unchanged(image);
                }
            }
        };

        let rewritten = resolved != trimmed_image;
        ResolvedImageRef {
            original: image.to_owned(),
            resolved,
            rewritten,
        }
    }
}

fn unchanged(image: &str) -> ResolvedImageRef {
    ResolvedImageRef {
        original: image.to_owned(),
        resolved: image.to_owned(),
        rewritten: false,
    }
}

fn normalize_mirror_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let cleaned = without_scheme.trim_matches('/');
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_owned())
    }
}

fn is_explicit_registry(segment: &str) -> bool {
    segment.contains('.') || segment.contains(':') || segment == "localhost"
}

fn is_docker_hub_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("docker.io")
        || host.eq_ignore_ascii_case("index.docker.io")
        || host.eq_ignore_ascii_case("registry-1.docker.io")
        || host.eq_ignore_ascii_case("registry.hub.docker.com")
}
