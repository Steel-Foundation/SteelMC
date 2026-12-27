#![expect(missing_docs, reason = "benchmarks")]

use std::{
    hint::black_box,
    io::{self, Write},
};

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use tokio::{
    io::{BufWriter, sink},
    runtime::{Builder, Runtime},
};

use steel_protocol::{
    packet_reader::TCPNetworkDecoder,
    packet_traits::{ClientPacket, CompressionInfo, EncodedPacket},
    packet_writer::TCPNetworkEncoder,
    utils::ConnectionProtocol,
};
use steel_utils::serial::WriteTo;

const AES_KEY: [u8; 16] = [0x42; 16];
const SMALL_PAYLOAD_BYTES: usize = 512;
const CHUNK_PAYLOAD_BYTES: usize = 256 * 1024;

const PAYLOAD_SEED: u64 = 0x2545_f491_4f6c_dd1d;
const LCG_MULTIPLIER: u64 = 6_364_136_223_846_793_005;
const LCG_INCREMENT: u64 = 1_442_695_040_888_963_407;
const NOISE_SHIFT: u32 = 33;
const PALETTE_RUN_BYTES: usize = 48;
const NOISE_RUN_BYTES: usize = 16;
const PALETTE_PATTERN: [u8; 8] = [0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x00, 0x00];

struct BulkPacket<'a> {
    payload: &'a [u8],
}

impl WriteTo for BulkPacket<'_> {
    fn write(&self, writer: &mut impl Write) -> io::Result<()> {
        writer.write_all(self.payload)
    }
}

impl ClientPacket for BulkPacket<'_> {
    fn get_id(&self, _protocol: ConnectionProtocol) -> Option<i32> {
        Some(0)
    }
}

fn realistic_payload(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut state = PAYLOAD_SEED;
    let cycle = PALETTE_RUN_BYTES + NOISE_RUN_BYTES;
    while out.len() < len {
        if out.len() % cycle < PALETTE_RUN_BYTES {
            out.extend_from_slice(&PALETTE_PATTERN);
        } else {
            state = state
                .wrapping_mul(LCG_MULTIPLIER)
                .wrapping_add(LCG_INCREMENT);
            out.push((state >> NOISE_SHIFT) as u8);
        }
    }
    out.truncate(len);
    out
}

#[derive(Clone, Copy)]
struct Case {
    name: &'static str,
    payload_len: usize,
    compressed: bool,
    encrypted: bool,
}

impl Case {
    fn compression(self) -> Option<CompressionInfo> {
        if self.compressed {
            Some(CompressionInfo::default())
        } else {
            None
        }
    }

    fn id(self) -> BenchmarkId {
        BenchmarkId::new(
            self.name,
            format!(
                "{}B/{}{}",
                self.payload_len,
                if self.compressed { "compressed" } else { "raw" },
                if self.encrypted { "+encrypted" } else { "" }
            ),
        )
    }
}

const CASES: [Case; 7] = [
    Case {
        name: "small",
        payload_len: SMALL_PAYLOAD_BYTES,
        compressed: false,
        encrypted: false,
    },
    Case {
        name: "small",
        payload_len: SMALL_PAYLOAD_BYTES,
        compressed: false,
        encrypted: true,
    },
    Case {
        name: "small",
        payload_len: SMALL_PAYLOAD_BYTES,
        compressed: true,
        encrypted: true,
    },
    Case {
        name: "chunk",
        payload_len: CHUNK_PAYLOAD_BYTES,
        compressed: false,
        encrypted: false,
    },
    Case {
        name: "chunk",
        payload_len: CHUNK_PAYLOAD_BYTES,
        compressed: true,
        encrypted: false,
    },
    Case {
        name: "chunk",
        payload_len: CHUNK_PAYLOAD_BYTES,
        compressed: false,
        encrypted: true,
    },
    Case {
        name: "chunk",
        payload_len: CHUNK_PAYLOAD_BYTES,
        compressed: true,
        encrypted: true,
    },
];

fn encode_packet(case: Case, payload: &[u8]) -> EncodedPacket {
    EncodedPacket::from_bare(
        BulkPacket { payload },
        case.compression(),
        ConnectionProtocol::Play,
    )
    .expect("benchmark packet should encode")
}

fn wire_bytes(runtime: &Runtime, case: Case, payload: &[u8]) -> Vec<u8> {
    let packet = encode_packet(case, payload);
    let mut wire = Vec::with_capacity(packet.encoded_data.len());
    let mut encoder = TCPNetworkEncoder::new(&mut wire);
    if case.encrypted {
        encoder.set_encryption(&AES_KEY);
    }
    runtime
        .block_on(encoder.write_packet(&packet))
        .expect("benchmark packet should write");
    wire
}

fn bench_encode(c: &mut Criterion, runtime: &Runtime) {
    let mut group = c.benchmark_group("network_codec/encode");
    for case in CASES {
        let payload = realistic_payload(case.payload_len);
        group.throughput(Throughput::Bytes(case.payload_len as u64));
        group.bench_function(case.id(), |b| {
            b.to_async(runtime).iter(|| async {
                let packet = encode_packet(case, &payload);
                let mut encoder = TCPNetworkEncoder::new(BufWriter::new(sink()));
                if case.encrypted {
                    encoder.set_encryption(&AES_KEY);
                }
                encoder
                    .write_packet(black_box(&packet))
                    .await
                    .expect("benchmark packet should write");
            });
        });
    }
    group.finish();
}

fn bench_decode(c: &mut Criterion, runtime: &Runtime) {
    let mut group = c.benchmark_group("network_codec/decode");
    for case in CASES {
        let payload = realistic_payload(case.payload_len);
        let wire = wire_bytes(runtime, case, &payload);
        group.throughput(Throughput::Bytes(case.payload_len as u64));
        group.bench_function(case.id(), |b| {
            b.to_async(runtime).iter(|| async {
                let mut decoder = TCPNetworkDecoder::new(wire.as_slice());
                if let Some(compression) = case.compression() {
                    decoder.set_compression(compression.threshold);
                }
                if case.encrypted {
                    decoder.set_encryption(&AES_KEY);
                }
                let packet = decoder
                    .get_raw_packet()
                    .await
                    .expect("benchmark packet should decode");
                black_box(packet.payload().len());
            });
        });
    }
    group.finish();
}

fn bench_write_batching(c: &mut Criterion, runtime: &Runtime) {
    const BURST_PACKETS: usize = 64;
    const BURST_PACKET_BYTES: usize = 128;

    let mut group = c.benchmark_group("network_codec/write_burst");
    let payload = realistic_payload(BURST_PACKET_BYTES);
    let packets: Vec<EncodedPacket> = (0..BURST_PACKETS)
        .map(|_| {
            encode_packet(
                Case {
                    name: "small",
                    payload_len: BURST_PACKET_BYTES,
                    compressed: false,
                    encrypted: false,
                },
                &payload,
            )
        })
        .collect();

    for encrypted in [false, true] {
        let suffix = if encrypted { "+encrypted" } else { "" };
        group.bench_function(format!("per_packet_flush{suffix}"), |b| {
            b.to_async(runtime).iter(|| async {
                let mut encoder = TCPNetworkEncoder::new(BufWriter::new(sink()));
                if encrypted {
                    encoder.set_encryption(&AES_KEY);
                }
                for packet in &packets {
                    encoder
                        .write_packet(packet)
                        .await
                        .expect("benchmark packet should write");
                }
            });
        });
        group.bench_function(format!("coalesced_flush{suffix}"), |b| {
            b.to_async(runtime).iter(|| async {
                let mut encoder = TCPNetworkEncoder::new(BufWriter::new(sink()));
                if encrypted {
                    encoder.set_encryption(&AES_KEY);
                }
                encoder
                    .write_packets(&packets)
                    .await
                    .expect("benchmark packets should write");
            });
        });
    }
    group.finish();
}

fn benches(c: &mut Criterion) {
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    bench_encode(c, &runtime);
    bench_decode(c, &runtime);
    bench_write_batching(c, &runtime);
}

criterion_group!(network_codec, benches);
criterion_main!(network_codec);
