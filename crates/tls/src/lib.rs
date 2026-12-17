//! 控制通道的 mTLS 传输层。
//!
//! 主控与节点之间原本是明文 TCP + 共享口令，口令和报单内容在公网上裸奔。
//! 这里用 rustls（ring 后端，纯 Rust，不要 cmake/nasm）把整条控制通道套进
//! 双向认证的 TLS：节点出示服务器证书，主控出示客户端证书，两边互验 CA。
//!
//! 证书用 `yixin-scope-node certs` 生成一套自签的 CA + 服务器 + 客户端证书，
//! 通过 `[[nodes]] tls = true` 打开。不是 mTLS 就必须显式关闭它，
//! 因为明文通道只适合回环或专线。

use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::server::WebPkiClientVerifier;
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};

/// 主控校验节点证书时用的服务器名。
///
/// 固定用这个名字，节点证书的 SAN 里带上它，主控就不必为每台机器配域名；
/// 换机器只换 CA 和证书，不动连接参数。
pub const SERVER_NAME: &str = "yixin-scope-node";

/// 证书目录里的标准文件名。
pub const CA_PEM: &str = "ca.pem";
pub const SERVER_PEM: &str = "server.pem";
pub const SERVER_KEY_PEM: &str = "server-key.pem";
pub const CLIENT_PEM: &str = "client.pem";
pub const CLIENT_KEY_PEM: &str = "client-key.pem";

/// 握手超时：防止半开连接把 accept 线程钉死。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// 安装 ring 加密后端。
///
/// 进程里若还有别的库装了 aws-lc-rs，rustls 会因为「多个后端」直接 panic；
/// 这里显式指定 ring，重复调用无副作用。
pub fn init() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 一条控制连接：明文或 TLS。
///
/// 节点和主控都只认这一个类型，`read_frame` / `write_frame` 照旧按
/// `Read`/`Write` 用，业务代码感觉不到差别。
pub enum Stream {
    Plain(TcpStream),
    Server(Box<StreamOwned<ServerConnection, TcpStream>>),
    Client(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Stream {
    /// 非阻塞探测对端是否已经关掉连接。
    ///
    /// TLS 会话是一个整体，不能像明文 socket 那样拆出读半边；而推送连接
    /// 只写不读，光靠写失败发现不了「对端只发了 FIN」这种情况。这里直接
    /// peek 底层 socket：读到 0 字节说明对端已关闭，读到任何字节说明对端
    /// 发了不该发的东西（推送通道本就没有入站帧），两种情况都按断开处理。
    ///
    /// 调用方需先把读超时设成很短的值，否则会阻塞。
    pub fn peer_closed(&self) -> bool {
        let mut probe = [0u8; 1];
        match self.tcp().peek(&mut probe) {
            Ok(_) => true,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                false
            }
            Err(_) => true,
        }
    }

    pub fn is_tls(&self) -> bool {
        !matches!(self, Stream::Plain(_))
    }

    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(tcp) => tcp,
            Stream::Server(s) => &s.sock,
            Stream::Client(s) => &s.sock,
        }
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.tcp().set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.tcp().set_write_timeout(timeout)
    }

    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        self.tcp().set_nodelay(nodelay)
    }

    /// 半关闭：TLS 连接先发 close_notify，再关底层 socket。
    pub fn shutdown(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(tcp) => tcp.shutdown(Shutdown::Both),
            Stream::Server(s) => {
                s.conn.send_close_notify();
                let _ = s.flush();
                s.sock.shutdown(Shutdown::Both)
            }
            Stream::Client(s) => {
                s.conn.send_close_notify();
                let _ = s.flush();
                s.sock.shutdown(Shutdown::Both)
            }
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(tcp) => tcp.read(buf),
            Stream::Server(s) => s.read(buf),
            Stream::Client(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(tcp) => tcp.write(buf),
            Stream::Server(s) => s.write(buf),
            Stream::Client(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(tcp) => tcp.flush(),
            Stream::Server(s) => s.flush(),
            Stream::Client(s) => s.flush(),
        }
    }
}

/// 节点侧：要求主控出示客户端证书。
pub struct Server {
    config: Arc<ServerConfig>,
}

impl Server {
    /// `cert`/`key` 是节点自己的服务器证书，`client_ca` 用来校验主控证书。
    pub fn from_files(cert: &Path, key: &Path, client_ca: &Path) -> Result<Self> {
        init();
        let certs = load_certs(cert)?;
        let key = load_key(key)?;
        let mut roots = RootCertStore::empty();
        for ca in load_certs(client_ca)? {
            roots.add(ca).context("主控证书的 CA 无法加入信任库")?;
        }
        let verifier = WebPkiClientVerifier::builder(Arc::new(roots))
            .build()
            .context("构建客户端证书校验器失败")?;
        let config = ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(certs, key)
            .context("节点证书与私钥不匹配")?;
        Ok(Server {
            config: Arc::new(config),
        })
    }

    /// 不要求客户端证书（仅供回环自测，正式部署请用 `from_files`）。
    pub fn without_client_auth(cert: &Path, key: &Path) -> Result<Self> {
        init();
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(load_certs(cert)?, load_key(key)?)
            .context("节点证书与私钥不匹配")?;
        Ok(Server {
            config: Arc::new(config),
        })
    }

    /// 完成 TLS 握手，失败时连接已被关闭。
    pub fn accept(&self, tcp: TcpStream) -> Result<Stream> {
        let mut stream = StreamOwned::new(
            ServerConnection::new(Arc::clone(&self.config)).context("初始化 TLS 服务端失败")?,
            tcp,
        );
        stream
            .sock
            .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
            .context("设置握手读超时失败")?;
        stream
            .sock
            .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
            .context("设置握手写超时失败")?;
        while stream.conn.is_handshaking() {
            let (read, wrote) = stream
                .conn
                .complete_io(&mut stream.sock)
                .context("TLS 握手失败")?;
            if read == 0 && wrote == 0 {
                bail!("对端在 TLS 握手完成前断开");
            }
        }
        if stream.conn.peer_certificates().is_none_or(|c| c.is_empty()) {
            bail!("对端未出示客户端证书");
        }
        stream
            .sock
            .set_read_timeout(None)
            .context("清除握手读超时失败")?;
        stream
            .sock
            .set_write_timeout(None)
            .context("清除握手写超时失败")?;
        Ok(Stream::Server(Box::new(stream)))
    }
}

/// 主控侧：信任指定的 CA，并出示客户端证书。
pub struct Client {
    config: Arc<ClientConfig>,
}

impl Client {
    pub fn from_files(ca: &Path, cert: &Path, key: &Path) -> Result<Self> {
        init();
        let mut roots = RootCertStore::empty();
        for der in load_certs(ca)? {
            roots.add(der).context("节点 CA 无法加入信任库")?;
        }
        let config = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_client_auth_cert(load_certs(cert)?, load_key(key)?)
            .context("主控证书与私钥不匹配")?;
        Ok(Client {
            config: Arc::new(config),
        })
    }

    /// 在已建立的 TCP 上完成 TLS 握手。
    pub fn connect(&self, tcp: TcpStream) -> Result<Stream> {
        let name = ServerName::try_from(SERVER_NAME).context("节点服务器名非法")?;
        let mut stream = StreamOwned::new(
            ClientConnection::new(Arc::clone(&self.config), name)
                .context("初始化 TLS 客户端失败")?,
            tcp,
        );
        stream
            .sock
            .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
            .context("设置握手读超时失败")?;
        stream
            .sock
            .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
            .context("设置握手写超时失败")?;
        while stream.conn.is_handshaking() {
            let (read, wrote) = stream
                .conn
                .complete_io(&mut stream.sock)
                .context("TLS 握手失败：请确认节点证书由同一 CA 签发")?;
            if read == 0 && wrote == 0 {
                bail!("对端在 TLS 握手完成前断开");
            }
        }
        stream
            .sock
            .set_read_timeout(None)
            .context("清除握手读超时失败")?;
        stream
            .sock
            .set_write_timeout(None)
            .context("清除握手写超时失败")?;
        Ok(Stream::Client(Box::new(stream)))
    }
}

/// 一套证书在磁盘上的位置。
#[derive(Clone, Debug)]
pub struct Paths {
    pub ca: PathBuf,
    pub cert: PathBuf,
    pub key: PathBuf,
}

impl Paths {
    /// 节点侧：自己的服务器证书 + 用来校验主控的 CA。
    pub fn server(dir: &Path) -> Self {
        Paths {
            ca: dir.join(CA_PEM),
            cert: dir.join(SERVER_PEM),
            key: dir.join(SERVER_KEY_PEM),
        }
    }

    /// 主控侧：自己的客户端证书 + 用来校验节点的 CA。
    pub fn client(dir: &Path) -> Self {
        Paths {
            ca: dir.join(CA_PEM),
            cert: dir.join(CLIENT_PEM),
            key: dir.join(CLIENT_KEY_PEM),
        }
    }

    pub fn server_tls(&self) -> Result<Server> {
        Server::from_files(&self.cert, &self.key, &self.ca)
    }

    pub fn client_tls(&self) -> Result<Client> {
        Client::from_files(&self.ca, &self.cert, &self.key)
    }

    /// 缺哪个文件就明确报出哪个，别让运维去猜。
    pub fn ensure_present(&self) -> Result<()> {
        for path in [&self.ca, &self.cert, &self.key] {
            if !path.exists() {
                bail!(
                    "缺少证书文件 {}；先执行 `yixin-scope-node certs --root <数据目录>` 生成",
                    path.display()
                );
            }
        }
        Ok(())
    }
}

/// 生成一套自签证书：CA、节点服务器证书、主控客户端证书。
///
/// 全公司一套 CA 就够：每台机器复制同一份 `ca.pem`/`server*.pem`/`client*.pem`，
/// 节点只认这个 CA 签发的客户端证书，主控只认这个 CA 签发的节点证书。
/// `extra_sans` 可以补节点机的域名或公网 IP，回环与 `yixin-scope-node` 名字默认就有。
pub fn generate(dir: &Path, extra_sans: &[String]) -> Result<()> {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
        KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
    };

    fs::create_dir_all(dir).with_context(|| format!("创建证书目录 {} 失败", dir.display()))?;

    let ca_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).context("生成 CA 私钥失败")?;
    let mut ca_params = CertificateParams::new(Vec::new()).context("构造 CA 参数失败")?;
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "YiXinScope Control CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let ca_cert = ca_params.self_signed(&ca_key).context("签发 CA 失败")?;

    let mut sans = vec![SERVER_NAME.to_string(), "127.0.0.1".to_string()];
    for san in extra_sans {
        if !san.trim().is_empty() && !sans.iter().any(|s| s == san.trim()) {
            sans.push(san.trim().to_string());
        }
    }
    let server_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).context("生成节点私钥失败")?;
    let mut server_params = CertificateParams::new(sans).context("构造节点证书参数失败")?;
    server_params
        .distinguished_name
        .push(DnType::CommonName, SERVER_NAME);
    server_params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let server_cert = server_params
        .signed_by(&server_key, &ca_cert, &ca_key)
        .context("签发节点证书失败")?;

    let client_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).context("生成主控私钥失败")?;
    let mut client_params = CertificateParams::new(vec!["yixin-controller".to_string()])
        .context("构造主控证书参数失败")?;
    client_params
        .distinguished_name
        .push(DnType::CommonName, "yixin-controller");
    client_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let client_cert = client_params
        .signed_by(&client_key, &ca_cert, &ca_key)
        .context("签发主控证书失败")?;

    write(dir.join(CA_PEM), ca_cert.pem())?;
    write(dir.join(SERVER_PEM), server_cert.pem())?;
    write(dir.join(SERVER_KEY_PEM), server_key.serialize_pem())?;
    write(dir.join(CLIENT_PEM), client_cert.pem())?;
    write(dir.join(CLIENT_KEY_PEM), client_key.serialize_pem())?;
    Ok(())
}

fn write(path: PathBuf, body: String) -> Result<()> {
    fs::write(&path, body).with_context(|| format!("写入 {} 失败", path.display()))?;
    // Windows 上私钥没有 POSIX 权限位，只能靠目录权限；这里至少提示一句。
    Ok(())
}

fn load_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let body = fs::read(path).with_context(|| format!("读取证书 {} 失败", path.display()))?;
    let certs: Vec<_> = rustls_pemfile::certs(&mut body.as_slice())
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("解析证书 {} 失败", path.display()))?;
    if certs.is_empty() {
        bail!("证书文件 {} 里没有 PEM 证书", path.display());
    }
    Ok(certs)
}

fn load_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    let body = fs::read(path).with_context(|| format!("读取私钥 {} 失败", path.display()))?;
    let key = rustls_pemfile::private_key(&mut body.as_slice())
        .with_context(|| format!("解析私钥 {} 失败", path.display()))?;
    key.ok_or_else(|| anyhow::anyhow!("私钥文件 {} 里没有 PEM 私钥", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yixin-scope-tls-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn 生成证书后两端可以互认() {
        let dir = temp_dir("ok");
        generate(&dir, &[]).unwrap();
        for name in [
            CA_PEM,
            SERVER_PEM,
            SERVER_KEY_PEM,
            CLIENT_PEM,
            CLIENT_KEY_PEM,
        ] {
            assert!(dir.join(name).exists(), "{name} 未生成");
        }
        let server = Paths::server(&dir).server_tls().unwrap();
        let client = Paths::client(&dir).client_tls().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            let mut stream = server.accept(tcp).unwrap();
            stream.write_all(b"pong").unwrap();
            stream.flush().unwrap();
            let mut line = String::new();
            BufReader::new(&mut stream).read_line(&mut line).unwrap();
            line
        });
        let tcp = TcpStream::connect(addr).unwrap();
        let mut stream = client.connect(tcp).unwrap();
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"pong");
        stream.write_all(b"ping\n").unwrap();
        stream.flush().unwrap();
        assert_eq!(handle.join().unwrap(), "ping\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 没有客户端证书的连接被拒绝() {
        let dir = temp_dir("no-client");
        generate(&dir, &[]).unwrap();
        let server = Paths::server(&dir).server_tls().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle =
            std::thread::spawn(move || server.accept(listener.accept().unwrap().0).is_err());

        let tcp = TcpStream::connect(addr).unwrap();
        let mut roots = RootCertStore::empty();
        roots
            .add(load_certs(&dir.join(CA_PEM)).unwrap().remove(0))
            .unwrap();
        let cfg = ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        let mut stream = StreamOwned::new(ClientConnection::new(Arc::new(cfg), name).unwrap(), tcp);
        // 握手必然失败；失败也可能表现为写成功但读不到数据。
        let mut failed = false;
        for _ in 0..4 {
            if stream.conn.complete_io(&mut stream.sock).is_err() {
                failed = true;
                break;
            }
            if !stream.conn.is_handshaking() {
                break;
            }
        }
        let _ = failed;
        assert!(handle.join().unwrap(), "节点接受了没有客户端证书的连接");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 另一套_ca_签发的客户端被拒绝() {
        let server_dir = temp_dir("ca-a");
        let client_dir = temp_dir("ca-b");
        generate(&server_dir, &[]).unwrap();
        generate(&client_dir, &[]).unwrap();
        let server = Paths::server(&server_dir).server_tls().unwrap();
        // 用 B 的 CA 签的客户端证书、但信任 A 的 CA：握手必须失败。
        let client = Client::from_files(
            &client_dir.join(CA_PEM),
            &client_dir.join(CLIENT_PEM),
            &client_dir.join(CLIENT_KEY_PEM),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle =
            std::thread::spawn(move || server.accept(listener.accept().unwrap().0).is_err());
        let result = client.connect(TcpStream::connect(addr).unwrap());
        assert!(result.is_err(), "节点接受了另一套 CA 签发的客户端证书");
        assert!(handle.join().unwrap());
        let _ = fs::remove_dir_all(&server_dir);
        let _ = fs::remove_dir_all(&client_dir);
    }

    #[test]
    fn 缺证书文件时报出具体路径() {
        let dir = temp_dir("missing");
        let paths = Paths::server(&dir);
        let err = paths.ensure_present().unwrap_err().to_string();
        assert!(err.contains(CA_PEM), "错误信息没指出缺哪个文件：{err}");
    }
}
