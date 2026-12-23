//! 仅用于 Slice 0 的真实 STDIO 子进程，不连接任何实例。
use base64::{Engine, engine::general_purpose::STANDARD};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use std::io::Cursor;

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Input {
    message: String,
}
#[derive(Clone)]
struct Probe {
    tool_router: ToolRouter<Self>,
}
#[tool_router]
impl Probe {
    #[tool(description = "返回文本与无损 PNG")]
    async fn probe(
        &self,
        Parameters(input): Parameters<Input>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        tracing::info!("处理 probe 调用");
        let pixels = image::RgbaImage::from_pixel(2, 3, image::Rgba([12, 34, 56, 255]));
        let mut png = Cursor::new(Vec::new());
        pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
        Ok(CallToolResult::success(vec![
            ContentBlock::text(input.message),
            ContentBlock::image(STANDARD.encode(png.into_inner()), "image/png"),
        ]))
    }
}
#[tool_handler(router = self.tool_router)]
impl ServerHandler for Probe {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    tracing::info!("启动隔离 MCP 探针");
    Probe {
        tool_router: Probe::tool_router(),
    }
    .serve(rmcp::transport::stdio())
    .await?
    .waiting()
    .await?;
    Ok(())
}
