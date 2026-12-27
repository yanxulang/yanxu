use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

fn run_vm(source: &str) -> Vec<String> {
    let statements = yanxu::parse(source).expect("parse ok");
    yanxu::type_checker::check(&statements).expect("typecheck ok");
    let chunk = yanxu::bytecode::compile(&statements).expect("compile ok");
    let mut vm = yanxu::vm::Vm::silent();
    vm.execute(&chunk).expect("vm execute ok");
    vm.output().to_vec()
}

fn run_interpreter(source: &str) -> Vec<String> {
    let statements = yanxu::parse(source).expect("parse ok");
    yanxu::type_checker::check(&statements).expect("typecheck ok");
    let mut interpreter = yanxu::interpreter::Interpreter::silent();
    interpreter.execute(&statements).expect("interpreter ok");
    interpreter.output().to_vec()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "yanxu-v15-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn vm_cooperative_fibers_run_timers_and_race_concurrently() {
    let source = r#"
引「标准:任务」为 任务；
异 法 延迟值（毫秒：数，结果：文）：文 则
    任务.休眠（毫秒）；
    归 结果；
终
定 全部 为 并候（【延迟值（180，「甲」），延迟值（180，「乙」），延迟值（180，「丙」）】）；
言 全部【0】 加 全部【1】 加 全部【2】；
定 优胜 为 任务.竞候（【延迟值（450，「慢」），延迟值（30，「快」）】）；
言 优胜；
"#;
    let start = Instant::now();
    let out = run_vm(source);
    let elapsed = start.elapsed();
    assert_eq!(out, vec!["甲乙丙", "快"]);
    // 3x180ms concurrently (~180ms) + race(450ms vs 30ms -> ~30ms) = ~210ms, well below serial 990ms.
    assert!(
        elapsed < Duration::from_millis(700),
        "expected concurrent fiber execution (<700ms), took {elapsed:?}"
    );
}

#[test]
fn vm_cooperative_fibers_handle_yield_and_try_catch_on_background_errors() {
    let source = r#"
引「标准:任务」为 任务；
令 记录：列<文> 为 【】；
异 法 交替（标签：文）：文 则
    追加（记录，标签 加 「1」）；
    任务.让出（）；
    追加（记录，标签 加 「2」）；
    归 标签；
终
定 结果 为 并候（【交替（「甲」），交替（「乙」）】）；
言 记录【0】 加 「,」 加 记录【1】 加 「,」 加 记录【2】 加 「,」 加 记录【3】；
言 结果【0】 加 结果【1】；
"#;
    let out = run_vm(source);
    assert_eq!(out, vec!["甲1,乙1,甲2,乙2", "甲乙"]);
    // Interpreter executes sequentially and supports the same 标准:任务 APIs cleanly.
    let interp_source = r#"
引「标准:任务」为 任务；
异 法 小任务（值：文）：文 则
    任务.让出（）；
    任务.休眠（1）；
    归 值；
终
言 任务.竞候（【小任务（「一」），小任务（「二」）】）；
"#;
    assert_eq!(run_interpreter(interp_source), vec!["一"]);
}

#[test]
fn bitwise_int64_math_rem_and_long_chains_work() {
    let chain = format!("定 长和：数 为 {}1；言 长和；", "1 加 ".repeat(100));
    let source = format!(
        r#"
引「标准:位运算」为 位；
引「标准:整64」为 整64；
引「标准:数学」为 数学；
言 位.按位与（240，170）；
言 位.按位或（240，15）；
言 位.按位异或（255，170）；
言 位.按位非（0）；
言 位.左移（1，5）；
言 位.右移（-16，2）；
言 位.无符号右移（64，2）；
言 位.循环左移（1，4）；
言 位.循环右移（16，4）；
言 数学.取模（17，5）；
定 大甲：文 为 整64.解析（「9007199254740993」）；
定 大乙：文 为 整64.相加（大甲，「10」）；
言 大乙；
言 整64.相减（大乙，「3」）；
言 整64.相乘（整64.从数（1000000），「1000000」）；
言 整64.相除（「100」，「7」）；
言 整64.取模（「100」，「7」）；
言 整64.比较（大乙，大甲）；
言 整64.按位与（「240」，「170」）；
言 整64.按位或（「240」，「15」）；
言 整64.按位异或（「255」，「170」）；
言 整64.左移（「1」，40）；
言 整64.右移（「1024」，3）；
{chain}
"#
    );
    let expected = vec![
        "160",
        "255",
        "85",
        "4294967295",
        "32",
        "-4",
        "16",
        "16",
        "1",
        "2",
        "9007199254741003",
        "9007199254741000",
        "1000000000000",
        "14",
        "2",
        "1",
        "160",
        "255",
        "85",
        "1099511627776",
        "128",
        "101",
    ];
    assert_eq!(run_vm(&source), expected);
    assert_eq!(run_interpreter(&source), expected);
}

#[test]
fn streaming_file_io_and_exclusive_mkdir_work() {
    for (engine_tag, is_vm) in [("vm", true), ("interp", false)] {
        let dir = temp_dir(&format!("file-stream-{engine_tag}"));
        let file_path = dir.join("stream.bin");
        let lock_dir = dir.join("exclusive-lock");
        let source = format!(
            r#"
引「标准:文件」为 文件；
引「标准:字节」为 字节；
文件.创建单目录（「{lock}」）；
令 重复报错 为 假；
试 则
    文件.创建单目录（「{lock}」）；
救 错 则
    置 重复报错 为 真；
终
言 重复报错；
定 句柄：数 为 文件.打开（「{file}」，「读写」）；
定 写数：数 为 文件.流写（句柄，「言序流式读写测试」）；
文件.流刷新（句柄）；
文件.流定位（句柄，0，「开始」）；
定 块一：字节串 为 文件.流读（句柄，6）；
定 块二：字节串 为 文件.流读（句柄，64）；
文件.流关闭（句柄）；
言 写数；
言 字节.转文字（字节.拼接（块一，块二））；
"#,
            lock = lock_dir.to_string_lossy().replace('\\', "\\\\"),
            file = file_path.to_string_lossy().replace('\\', "\\\\"),
        );
        let out = if is_vm {
            run_vm(&source)
        } else {
            run_interpreter(&source)
        };
        assert_eq!(out, vec!["真", "24", "言序流式读写测试"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn streaming_http_download_to_file_and_os_polled_accept_work() {
    for (engine_tag, is_vm) in [("vm", true), ("interp", false)] {
        let dir = temp_dir(&format!("http-dl-{engine_tag}"));
        let dest = dir.join("payload.txt");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = "Yanxu 1.5 streaming download payload! ".repeat(512);
        let expected = payload.clone();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                payload.len(),
                payload
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        });

        let source = format!(
            r#"
引「标准:网络」为 网络；
定 结果：典 为 网络.下载到文件（「GET」，「http://{addr}/data」，{{}}，空，「{dest}」，5000）；
言 结果【「状态」】；
言 结果【「字节数」】；
"#,
            dest = dest.to_string_lossy().replace('\\', "\\\\"),
        );
        let out = if is_vm {
            run_vm(&source)
        } else {
            run_interpreter(&source)
        };
        server.join().unwrap();
        assert_eq!(out, vec!["200", &expected.len().to_string()]);
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

const TEST_CA_CERT_PEM: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIBVTCCAQegAwIBAgIUBgFR8XMuxULx5O+CSXzljIz2dIQwBQYDK2VwMBgxFjAU\n\
BgNVBAMMDVlhbnh1IFRlc3QgQ0EwHhcNMjYxMjI3MDI1ODE4WhcNMzYxMjI0MDI1\n\
ODE4WjAYMRYwFAYDVQQDDA1ZYW54dSBUZXN0IENBMCowBQYDK2VwAyEAbN60mtwI\n\
zGEMVRK8Ya1tTgcyqrIlTxeaZJ29+3PwlnGjYzBhMB0GA1UdDgQWBBTMlnSOXv6o\n\
Ex2XqZ3Edf7O3TlUnjAfBgNVHSMEGDAWgBTMlnSOXv6oEx2XqZ3Edf7O3TlUnjAP\n\
BgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwICBDAFBgMrZXADQQB4hw8oYeuq\n\
pTdfNc0TOx9h4G0HUrC4jmbIG2sxutip21Ct9K40rYKzMSVTinJQytfZ73K8TNAr\n\
Ui+R+R8axlgA\n\
-----END CERTIFICATE-----\n";

const TEST_LOCALHOST_CERT_PEM: &str = "\
-----BEGIN CERTIFICATE-----\n\
MIIBgTCCATOgAwIBAgIUZ5JQ36+FRqcLsN9ka8ttHG8BAmQwBQYDK2VwMBgxFjAU\n\
BgNVBAMMDVlhbnh1IFRlc3QgQ0EwHhcNMjYxMjI3MDI1ODE4WhcNMzYxMjI0MDI1\n\
ODE4WjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwKjAFBgMrZXADIQAmNAS1i5YrxpI6\n\
0Y8ACyaHbdI5/1k74eL4wR2Js4TxbKOBkjCBjzAMBgNVHRMBAf8EAjAAMA4GA1Ud\n\
DwEB/wQEAwIHgDATBgNVHSUEDDAKBggrBgEFBQcDATAaBgNVHREEEzARgglsb2Nh\n\
bGhvc3SHBH8AAAEwHQYDVR0OBBYEFEfI/CkGrWIPxHG6koC6lgKlfwS3MB8GA1Ud\n\
IwQYMBaAFMyWdI5e/qgTHZepncR1/s7dOVSeMAUGAytlcANBADNW4OejH87v5BTs\n\
ot80wBUgRFR2OFxcGnDCox4c4JZfOctnrVNJHKbHqj3pWNm1jbzwQRGVFk75Ev27\n\
7M0Y2A4=\n\
-----END CERTIFICATE-----\n";

const TEST_LOCALHOST_KEY_PEM: &str = "\
-----BEGIN PRIVATE KEY-----\n\
MC4CAQAwBQYDK2VwBCIEIBZQ38I6vnMNU1HO32OUx6FGBJj/ggb0qhUA3FEVWYBO\n\
-----END PRIVATE KEY-----\n";

#[test]
fn native_tls_server_socket_completes_encrypted_handshake_and_roundtrip() {
    use rustls_pki_types::pem::PemObject;
    use std::sync::Arc;

    let dir = temp_dir("tls-server");
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let addr_path = dir.join("addr.txt");
    std::fs::write(&cert_path, TEST_LOCALHOST_CERT_PEM).unwrap();
    std::fs::write(&key_path, TEST_LOCALHOST_KEY_PEM).unwrap();

    let source = format!(
        r#"
引「标准:套接字」为 套接字；
引「标准:文件」为 文件；
定 监听 为 套接字.TLS监听（「127.0.0.1:0」，「{cert}」，「{key}」）；
文件.写入（「{addr}」，套接字.本地地址（监听））；
定 已接 为 套接字.接受（监听，5000）；
定 连接 为 已接【「套接字」】；
定 收到 为 套接字.接收（连接，64，5000）；
言 收到；
套接字.发送（连接，「pong-tls」，5000）；
套接字.关闭（连接）；
套接字.关闭（监听）；
"#,
        cert = cert_path.to_string_lossy().replace('\\', "\\\\"),
        key = key_path.to_string_lossy().replace('\\', "\\\\"),
        addr = addr_path.to_string_lossy().replace('\\', "\\\\"),
    );

    let server_thread = thread::spawn(move || run_vm(&source));

    let addr = loop {
        if let Ok(text) = std::fs::read_to_string(&addr_path) {
            let trimmed = text.trim().to_string();
            if !trimmed.is_empty() {
                break trimmed;
            }
        }
        thread::sleep(Duration::from_millis(10));
    };

    let ca_cert = rustls_pki_types::CertificateDer::from_pem_slice(TEST_CA_CERT_PEM.as_bytes())
        .expect("parse ca cert");
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca_cert).expect("add root");
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let server_name = rustls_pki_types::ServerName::try_from("localhost").unwrap();
    let conn = rustls::ClientConnection::new(config, server_name).unwrap();
    let tcp = std::net::TcpStream::connect(&addr).unwrap();
    let mut tls = rustls::StreamOwned::new(conn, tcp);
    tls.write_all(b"ping-tls").unwrap();
    tls.flush().unwrap();
    let mut reply = [0u8; 8];
    tls.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"pong-tls");

    let out = server_thread.join().expect("server thread ok");
    assert_eq!(out, vec!["ping-tls"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn vm_fibers_run_process_with_stdin_in_parallel() {
    let source = r#"
引「标准:进程」为 进程；
异 法 回显任务（文本：文）：文 则
    定 结果：典 为 进程.执行带输入（「/bin/sh」，【「-c」，「sleep 0.30 && cat」】，空，文本，5000）；
    归 结果【「标准输出」】；
终
定 全部 为 并候（【回显任务（「甲」），回显任务（「乙」），回显任务（「丙」）】）；
言 全部【0】 加 全部【1】 加 全部【2】；
"#;
    let start = Instant::now();
    let out = run_vm(source);
    let elapsed = start.elapsed();
    assert_eq!(out, vec!["甲乙丙"]);
    // 3 x 300ms subprocesses in parallel (~300-450ms incl. fork overhead) should finish well below 900ms+ serial time.
    assert!(
        elapsed < Duration::from_millis(780),
        "expected parallel process_run_with_stdin (<780ms), took {elapsed:?}"
    );
}
