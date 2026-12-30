//! A service with its own encoding, in a crate module next to another service.

use ras_channel_core::{ChannelResult, Codec, Frame, Refusal};
use ras_channel_macro::channel_service;
use serde::{Serialize, de::DeserializeOwned};
use std::error::Error;

/// JSON with every bit flipped, in binary frames.
pub struct Flipped;

impl Codec for Flipped {
    fn encode<T: Serialize>(message: &T) -> Result<Frame, Box<dyn Error + Send + Sync>> {
        let json = serde_json::to_vec(message)?;
        Ok(Frame::Binary(json.iter().map(|byte| !byte).collect()))
    }

    fn decode<T: DeserializeOwned>(frame: &Frame) -> Result<T, Box<dyn Error + Send + Sync>> {
        let Frame::Binary(bytes) = frame else {
            return Err("expected a binary frame".into());
        };
        let json: Vec<u8> = bytes.iter().map(|byte| !byte).collect();
        Ok(serde_json::from_slice(&json)?)
    }
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Reply {
    Sum(u64),
    Refused(Refusal),
}

impl From<Refusal> for Reply {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

channel_service!({
    service_name: Sums,
    base_path: "/",
    codec: Flipped,
    channels: [
        UNAUTHORIZED sum: sum/{caller: u64} {
            receive: [UNAUTHORIZED Add(u64)],
            send: Reply,
        },
    ],
});

// A second service in the same module does not clash with the first.
channel_service!({
    service_name: Others,
    base_path: "/",
    channels: [UNAUTHORIZED sum: other { send: Reply }],
});

struct Service;

impl SumsTrait for Service {
    async fn sum(&self, caller: u64, mut channel: SumsSumChannel) -> ChannelResult {
        let mut sum = caller;
        while let Some(SumsSumIncoming::Add(number)) = channel.recv().await {
            sum += number;
            channel.send(Reply::Sum(sum)).await?;
        }
        Ok(())
    }
}

impl OthersTrait for Service {
    async fn sum(&self, _channel: OthersSumChannel) -> ChannelResult {
        Ok(())
    }
}

#[tokio::test]
async fn both_sides_use_the_codec_of_the_definition() {
    let router = SumsBuilder::new(Service)
        .build()
        .merge(OthersBuilder::new(Service).build());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let mut channel = SumsClient::new(url).sum(1).await.unwrap();
    for (number, sum) in [(2, 3), (3, 6)] {
        channel.send(SumsSumIncoming::Add(number)).await.unwrap();
        assert_eq!(channel.recv().await.unwrap(), Reply::Sum(sum));
    }
}
