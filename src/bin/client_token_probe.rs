use librespot_protocol::clienttoken_http::{ClientTokenRequest, ClientTokenRequestType};
use protobuf::Message;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut request = ClientTokenRequest::new();
    request.request_type = ClientTokenRequestType::REQUEST_CLIENT_DATA_REQUEST.into();
    let data = request.mut_client_data();
    data.client_version = "1.2.34".into();
    data.client_id = "65b708073fc0480ea92a077233ca87bd".into();
    let connectivity = data.mut_connectivity_sdk_data();
    connectivity.device_id = "00000000-0000-0000-0000-000000000000".into();
    let windows = connectivity
        .platform_specific_data
        .mut_or_insert_default()
        .mut_desktop_windows();
    windows.os_version = 10;
    windows.os_build = 22631;
    windows.platform_id = 2;
    windows.unknown_value_6 = 9;
    windows.image_file_machine = 34404;
    windows.pe_machine = 34404;
    windows.unknown_value_10 = true;
    let body = request.write_to_bytes()?;
    let client = reqwest::Client::new();
    for content_type in [None, Some("application/x-protobuf")] {
        let mut builder = client
            .post("https://clienttoken.spotify.com/v1/clienttoken")
            .header("Accept", "application/x-protobuf")
            .body(body.clone());
        if let Some(content_type) = content_type {
            builder = builder.header("Content-Type", content_type);
        }
        let response = builder.send().await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        println!(
            "content_type={content_type:?} status={status} body_len={}",
            bytes.len()
        );
    }
    Ok(())
}
