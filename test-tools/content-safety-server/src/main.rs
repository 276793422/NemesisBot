//! content-safety-server 薄启动壳（router 构造在 lib，契约测试进程内复用）。

use clap::Parser;

#[derive(Parser)]
#[command(about = "本地内容安全模拟服务器（规范化审核合同）")]
struct Args {
    /// 监听端口（缺省 18090）
    #[arg(long, default_value_t = content_safety_server::DEFAULT_PORT)]
    port: u16,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let args = Args::parse();
    let state = content_safety_server::AppState::new();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", args.port))
        .await
        .expect("bind content-safety-server port");
    tracing::info!(
        "content-safety-server listening on http://127.0.0.1:{}{} (control: POST {})",
        args.port,
        content_safety_server::MODERATION_PATH,
        content_safety_server::CONTROL_PATH
    );
    axum::serve(listener, content_safety_server::app(state))
        .await
        .expect("serve");
}
