//! Local onboarding service. Only the setup WLAN accepts Wi-Fi changes.
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, Response, StatusCode, body::Incoming, header};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{
    board::DetectedBoard, installer::RunMode, portal_install::WebInstaller, portal_wifi::PortalWifi,
};

pub struct SetupAp {
    pub ssid: String,
    pub address: Ipv4Addr,
}

impl SetupAp {
    pub fn read(mode: RunMode) -> Option<Self> {
        if mode != RunMode::Live {
            return None;
        }
        Self::from_record(&std::fs::read_to_string("/run/tobi-ap/active").ok()?)
    }

    fn from_record(record: &str) -> Option<Self> {
        let mut lines = record.lines();
        let interface = lines.next()?;
        let ssid = lines.next()?;
        let address = lines.next()?.parse().ok()?;
        if interface.is_empty() || ssid.is_empty() || ssid.len() > 32 || lines.next().is_some() {
            return None;
        }
        Some(Self {
            ssid: ssid.to_owned(),
            address,
        })
    }
}

struct Portal {
    board: DetectedBoard,
    wifi: PortalWifi,
    installer: Arc<WebInstaller>,
}

type Reply = Response<Full<Bytes>>;

pub fn serve(board: DetectedBoard, args: crate::Args) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, 80)).await?;
        let portal = Arc::new(Portal {
            installer: WebInstaller::new(board.clone(), args),
            board,
            wifi: PortalWifi::default(),
        });
        let slots = Arc::new(tokio::sync::Semaphore::new(32));
        loop {
            let (stream, remote) = listener.accept().await?;
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let local = stream.local_addr()?;
            let portal = portal.clone();
            tokio::spawn(async move {
                let _slot = slot;
                let service = hyper::service::service_fn(move |request| {
                    let portal = portal.clone();
                    async move { Ok::<_, Infallible>(portal.reply(request, local, remote).await) }
                });
                let mut builder = hyper::server::conn::http1::Builder::new();
                builder.keep_alive(false).max_buf_size(16384);
                let connection = builder.serve_connection(TokioIo::new(stream), service);
                let _ = tokio::time::timeout(Duration::from_secs(10), connection).await;
            });
        }
    })
}

fn ipv4_file(path: &str) -> Option<Ipv4Addr> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub fn station_address() -> Option<Ipv4Addr> {
    ipv4_file("/run/tobi-station-address").filter(|address| UdpSocket::bind((*address, 0)).is_ok())
}

fn from_setup_network(ap: Option<Ipv4Addr>, local: IpAddr, remote: IpAddr) -> bool {
    matches!((ap, local, remote), (Some(ap), IpAddr::V4(dst), IpAddr::V4(src)) if dst == ap && ap.octets()[..3] == src.octets()[..3] && src != ap)
}

fn static_asset(path: &str) -> Option<(&str, &'static str)> {
    let name = path.strip_prefix('/')?;
    let mime = match name {
        "" | "index.html" => return Some(("index.html", "text/html; charset=utf-8")),
        "portal.js" | "catalog.js" | "install-stats.js" | "live-network.js"
        | "live-installer.js" | "live-proxy.js" => "text/javascript; charset=utf-8",
        "portal.css" => "text/css; charset=utf-8",
        "assets/ti-logo.png" => "image/png",
        "assets/am62l-evm.webp" => "image/webp",
        "assets/roboto-light.woff2"
        | "assets/roboto-regular.woff2"
        | "assets/roboto-medium.woff2" => "font/woff2",
        "assets/Roboto-LICENSE.txt" | "assets/ASSET-SOURCES.md" => "text/plain; charset=utf-8",
        _ => return None,
    };
    Some((name, mime))
}

fn response(status: StatusCode, mime: &str, bytes: impl Into<Bytes>) -> Reply {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("X-Frame-Options", "DENY")
        .header("Referrer-Policy", "no-referrer")
        .body(Full::new(bytes.into()))
        .unwrap()
}
fn json_response(status: StatusCode, value: Value) -> Reply {
    response(status, "application/json", value.to_string())
}
fn redirect(address: IpAddr) -> Reply {
    let mut reply = response(
        StatusCode::FOUND,
        "text/plain",
        "Open the board setup page.",
    );
    reply.headers_mut().insert(
        header::LOCATION,
        format!("http://{address}/").parse().unwrap(),
    );
    reply
}

impl Portal {
    async fn reply(
        &self,
        request: Request<Incoming>,
        local: SocketAddr,
        remote: SocketAddr,
    ) -> Reply {
        let ap = ipv4_file("/run/tobi-ap-address");
        let on_ap = from_setup_network(ap, local.ip(), remote.ip());
        let host = request
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or("");
        let ip = local.ip().to_string();
        let canonical = host == ip || host == format!("{ip}:80");
        let path = request.uri().path();
        let read = matches!(*request.method(), Method::GET | Method::HEAD);
        if on_ap && read && !canonical {
            return redirect(local.ip());
        }
        if path == "/api/installer" || path.starts_with("/api/installer/") {
            let known_address = match local.ip() {
                IpAddr::V4(ip) => {
                    on_ap
                        || (ip.is_loopback() && remote.ip().is_loopback())
                        || station_address() == Some(ip)
                        || crate::network::read().is_some_and(|n| {
                            n.ports.iter().any(|port| {
                                port.admin_up() != Some(false)
                                    && port.link() != crate::network::LinkState::Down
                                    && port
                                        .ipv4
                                        .as_deref()
                                        .and_then(|address| address.parse::<Ipv4Addr>().ok())
                                        == Some(ip)
                            })
                        })
                }
                _ => false,
            };
            if !canonical || !known_address {
                return json_response(
                    StatusCode::FORBIDDEN,
                    json!({"message":"Open the installer at the board’s network address."}),
                );
            }
            return installer_reply(Arc::clone(&self.installer), request).await;
        }
        if path == "/api/network" && read && canonical {
            let wired = crate::network::read()
                .and_then(|n| n.address())
                .map(|(_, addr)| addr);
            let station = station_address().filter(|address| Some(*address) != ap);
            return json_response(
                StatusCode::OK,
                json!({"board": self.board.name, "ssid":self.board.setup_ssid(),
                "apAddress":ap,"onAp":on_ap,"address":ip,"ethernet":wired,"station":station,
                "concurrent":crate::portal_wifi::concurrent_ap(),"wifi":self.wifi.status()}),
            );
        }
        if matches!(path, "/api/scan" | "/api/join") && request.method() == Method::POST {
            if !on_ap || !canonical || !same_origin_post(request.headers()) {
                return json_response(
                    StatusCode::FORBIDDEN,
                    json!({"message":"Join the board’s setup network to configure Wi-Fi."}),
                );
            }
            let result = if path == "/api/scan" {
                self.wifi.scan()
            } else {
                if request
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|h| h.to_str().ok())
                    != Some("application/json")
                {
                    return json_response(
                        StatusCode::UNSUPPORTED_MEDIA_TYPE,
                        json!({"message":"Expected JSON."}),
                    );
                }
                #[derive(Deserialize)]
                struct Join {
                    ssid: String,
                    password: String,
                    open: bool,
                }
                let Ok(body) = Limited::new(request.into_body(), 2048).collect().await else {
                    return json_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        json!({"message":"Request too large."}),
                    );
                };
                let Ok(join) = serde_json::from_slice::<Join>(&body.to_bytes()) else {
                    return json_response(
                        StatusCode::BAD_REQUEST,
                        json!({"message":"Invalid network settings."}),
                    );
                };
                self.wifi
                    .join(join.ssid, Zeroizing::new(join.password), join.open)
            };
            return match result {
                Ok(()) => json_response(StatusCode::ACCEPTED, json!({"accepted":true})),
                Err(e) => json_response(StatusCode::CONFLICT, json!({"message":e.to_string()})),
            };
        }
        if !read {
            return response(
                StatusCode::METHOD_NOT_ALLOWED,
                "text/plain",
                "Method unavailable",
            );
        }
        if path == "/board-context.js" {
            return response(
                StatusCode::OK,
                "text/javascript",
                "window.tobiOnBoard = true;",
            );
        }
        if let Some((file, mime)) = static_asset(path) {
            if let Ok(data) = std::fs::read(Path::new("/usr/share/tobi/portal").join(file)) {
                return response(StatusCode::OK, mime, data);
            }
        }
        if on_ap {
            redirect(local.ip())
        } else {
            response(StatusCode::NOT_FOUND, "text/plain", "Page unavailable")
        }
    }
}

fn same_origin_post(headers: &hyper::HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    headers.get(header::ORIGIN).and_then(|h| h.to_str().ok())
        == Some(format!("http://{host}").as_str())
        && headers.get("X-TOBI-Portal").and_then(|h| h.to_str().ok()) == Some("1")
}

async fn installer_reply(installer: Arc<WebInstaller>, request: Request<Incoming>) -> Reply {
    let path = request.uri().path();
    if path == "/api/installer" && matches!(*request.method(), Method::GET | Method::HEAD) {
        return match tokio::task::spawn_blocking(move || installer.snapshot()).await {
            Ok(status) => json_response(StatusCode::OK, status),
            Err(_) => json_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"message":"Installer status unavailable."}),
            ),
        };
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Review {
        image_id: String,
        storage_id: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Start {
        token: String,
        erase: bool,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Empty {}
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Proxy {
        mode: String,
        url: Option<String>,
    }
    enum Action {
        Refresh,
        Review(Review),
        Start(Start),
        Reboot,
        Proxy(Proxy),
    }

    if !matches!(
        path,
        "/api/installer/refresh"
            | "/api/installer/review"
            | "/api/installer/start"
            | "/api/installer/reboot"
            | "/api/installer/proxy"
    ) {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"message":"Unknown installer operation."}),
        );
    }
    if request.method() != Method::POST {
        return json_response(
            StatusCode::METHOD_NOT_ALLOWED,
            json!({"message":"Installer changes require POST."}),
        );
    }
    if !same_origin_post(request.headers()) {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({"message":"Submit this operation from the board installer."}),
        );
    }
    if request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/json")
    {
        return json_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({"message":"Expected JSON."}),
        );
    }
    let path = path.to_owned();
    let Ok(body) = Limited::new(request.into_body(), 2048).collect().await else {
        return json_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"message":"Request too large."}),
        );
    };
    let bytes = body.to_bytes();
    let action = match path.as_str() {
        "/api/installer/refresh" => {
            serde_json::from_slice::<Empty>(&bytes).map(|_| Action::Refresh)
        }
        "/api/installer/review" => serde_json::from_slice(&bytes).map(Action::Review),
        "/api/installer/start" => serde_json::from_slice(&bytes).map(Action::Start),
        "/api/installer/proxy" => serde_json::from_slice(&bytes).map(Action::Proxy),
        _ => serde_json::from_slice::<Empty>(&bytes).map(|_| Action::Reboot),
    };
    let Ok(action) = action else {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"message":"Invalid installer request."}),
        );
    };
    let worker = tokio::task::spawn_blocking(move || -> anyhow::Result<(StatusCode, Value)> {
        match action {
            Action::Refresh => installer.refresh(true),
            Action::Review(Review {
                image_id,
                storage_id,
            }) => {
                return Ok((StatusCode::OK, installer.review(&image_id, &storage_id)?));
            }
            Action::Start(Start { token, erase }) => installer.start(&token, erase)?,
            Action::Reboot => installer.reboot()?,
            Action::Proxy(Proxy { mode, url }) => installer.set_proxy(&mode, url.as_deref())?,
        }
        Ok((StatusCode::ACCEPTED, json!({"accepted":true})))
    });
    match worker.await {
        Ok(Ok((status, value))) => json_response(status, value),
        Ok(Err(error)) => json_response(
            StatusCode::CONFLICT,
            json!({"message":format!("{error:#}")}),
        ),
        Err(_) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message":"The installer worker stopped."}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_ap_reads_the_open_network_record_published_by_init() {
        let ap = SetupAp::from_record("wlan0\nTMDS62LEVM-TOBI-AP\n192.168.4.1\n").unwrap();
        assert_eq!(ap.ssid, "TMDS62LEVM-TOBI-AP");
        assert_eq!(ap.address, Ipv4Addr::new(192, 168, 4, 1));
        assert!(SetupAp::from_record("wlan0\nTMDS62LEVM-TOBI-AP\n").is_none());
    }
    #[test]
    fn network_changes_require_a_matching_origin_and_installer_header() {
        let mut headers = hyper::HeaderMap::new();
        headers.insert(header::HOST, "192.168.4.1".parse().unwrap());
        assert!(!same_origin_post(&headers));
        headers.insert("X-TOBI-Portal", "1".parse().unwrap());
        headers.insert(header::ORIGIN, "http://another-host".parse().unwrap());
        assert!(!same_origin_post(&headers));
        headers.insert(header::ORIGIN, "http://192.168.4.1".parse().unwrap());
        assert!(same_origin_post(&headers));
        headers.remove("X-TOBI-Portal");
        assert!(!same_origin_post(&headers));
    }

    #[test]
    fn captive_redirect_is_local_and_requires_an_ap_client() {
        let ap = "192.168.4.1".parse().unwrap();
        let local = IpAddr::V4(ap);
        let peer = "192.168.4.100".parse().unwrap();
        assert!(from_setup_network(Some(ap), local, peer));
        assert!(!from_setup_network(None, local, peer));
        assert!(!from_setup_network(
            Some(ap),
            "10.0.0.1".parse().unwrap(),
            peer
        ));
        assert!(!from_setup_network(
            Some(ap),
            local,
            "10.0.0.5".parse().unwrap()
        ));
        assert_eq!(
            redirect(local).headers()[header::LOCATION],
            "http://192.168.4.1/"
        );
        assert!(static_asset("/run/tobi-ap/active").is_none());
        assert!(static_asset("/assets/../../run/tobi-ap/active").is_none());
    }
}
