//! Shared authored regional waveform/metadata fixture; no natural-event claim.
use miniseed_rs::{ByteOrder, EncodingFormat, MseedRecord, NanoTime, Samples, encode};
use std::error::Error;
pub const STATIONS: [&str; 6] = ["REG01", "REG02", "REG03", "REG04", "REG05", "REG06"];
pub const CHANNELS: [&str; 3] = ["HHZ", "HHN", "HHE"];

#[allow(
    dead_code,
    reason = "the source integration tests consume this shared fixture"
)]
pub fn source_config() -> serde_json::Value {
    serde_json::json!({
        "source":{
            "fitting":{
                "model":{"model_id":"authored-regional-km-s","p_velocity_km_s":6.0,"s_velocity_km_s":3.5,"fractional_uncertainty":0.1},
                "grid":{"grid_id":"authored-regional-grid","crs":"EPSG:4326","min_latitude_deg":33.9,"max_latitude_deg":34.1,
                    "min_longitude_deg":-118.05,"max_longitude_deg":-117.95,"rows":9,"columns":9},
                "fixed_depth_km":10.0,"residual_tolerance_s":0.3,"minimum_stations":4,"maximum_hypotheses":4,
                "maximum_observations":64,"maximum_distance_km":200.0,"refinement_rounds":2,"maximum_evaluations":200000,
            },
            "availability_delay_nanos":0,"observation_window_nanos":30_000_000_000_u64,
            "event_lease_nanos":15_000_000_000_u64,"maximum_updates":64,"maximum_total_evaluations":2_000_000,
        },
        "indeterminate_phase":"assume_p",
    })
}
pub fn frame(
    station: &str,
    channel: &str,
    second: u8,
    sequence: u64,
    change: i32,
) -> Result<Vec<u8>, Box<dyn Error>> {
    frame_at(station, channel, u32::from(second), sequence, change)
}

pub fn frame_at(
    station: &str,
    channel: &str,
    second_of_day: u32,
    sequence: u64,
    change: i32,
) -> Result<Vec<u8>, Box<dyn Error>> {
    frame_with_onset(station, channel, second_of_day, sequence, change, 16)
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "the authored bounded waveform is intentionally quantized to digital i32 counts"
)]
pub fn frame_with_onset(
    station: &str,
    channel: &str,
    second_of_day: u32,
    sequence: u64,
    change: i32,
    onset_second: u32,
) -> Result<Vec<u8>, Box<dyn Error>> {
    if second_of_day >= 86_400 {
        return Err("authored regional waveform test exceeds one UTC day".into());
    }
    let values = (0..100_u32)
        .map(|index| {
            let age = second_of_day * 100 + index;
            let noise = match index % 5 {
                0 => 2,
                1 => -1,
                2 => 1,
                3 => -2,
                _ => 0,
            };
            let onset = onset_second * 100;
            if age < onset {
                noise + change
            } else {
                let elapsed = f64::from(age - onset);
                (400.0 * (-elapsed / 60.0).exp() * (elapsed * 0.7).sin()) as i32 + noise + change
            }
        })
        .collect();
    encode_frame(
        station,
        channel,
        NanoTime {
            year: 2017,
            day: 10,
            hour: u8::try_from(second_of_day / 3_600)?,
            minute: u8::try_from(second_of_day / 60 % 60)?,
            second: u8::try_from(second_of_day % 60)?,
            nanosecond: 0,
        },
        sequence,
        values,
    )
}

pub fn encode_frame(
    station: &str,
    channel: &str,
    start: NanoTime,
    sequence: u64,
    values: Vec<i32>,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let payload = encode(
        &MseedRecord::new_v3()
            .with_nslc("XF", station, "00", channel)
            .with_start_time(start)
            .with_sample_rate(100.0)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int(values)),
    )?;
    let station_id = format!("XF_{station}");
    let mut bytes = b"SE3D".to_vec();
    bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    bytes.extend_from_slice(&sequence.to_le_bytes());
    bytes.push(u8::try_from(station_id.len())?);
    bytes.extend_from_slice(station_id.as_bytes());
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}
pub fn metadata(sensitivity: &str, source: &str) -> String {
    metadata_with_locations(
        sensitivity,
        source,
        [
            (34.0, -118.0),
            (34.01, -118.0),
            (34.02, -118.0),
            (34.03, -118.0),
            (34.04, -118.0),
            (34.05, -118.0),
        ],
    )
}

pub fn metadata_with_locations(
    sensitivity: &str,
    source: &str,
    locations: [(f64, f64); 6],
) -> String {
    metadata_for_stations(sensitivity, source, STATIONS.into_iter().zip(locations))
}

pub fn metadata_for_stations<'a>(
    sensitivity: &str,
    source: &str,
    stations: impl IntoIterator<Item = (&'a str, (f64, f64))>,
) -> String {
    let stations = stations.into_iter().map(|(station, (latitude, longitude))| {
        let channels = CHANNELS.iter().map(|channel| {
            let (azimuth,dip) = match *channel { "HHZ" => (0,-90), "HHN" => (0,0), _ => (90,0) };
            format!(r#"<Channel code="{channel}" locationCode="00" startDate="2016-01-01T00:00:00Z"><Latitude>{latitude}</Latitude><Longitude>{longitude}</Longitude><Elevation>100</Elevation><Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip><SampleRate>100</SampleRate><Response>
<InstrumentSensitivity><Value>{sensitivity}</Value><Frequency>10</Frequency><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits></InstrumentSensitivity>
<Stage number="1"><PolesZeros><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits><PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType><NormalizationFactor>1.0007860909905932</NormalizationFactor><NormalizationFrequency>10</NormalizationFrequency><Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero><Zero number="1"><Real>0</Real><Imaginary>0</Imaginary></Zero><Pole number="2"><Real>-8.884</Real><Imaginary>-8.887</Imaginary></Pole><Pole number="3"><Real>-8.884</Real><Imaginary>8.887</Imaginary></Pole></PolesZeros><StageGain><Value>2</Value><Frequency>10</Frequency></StageGain></Stage>
<Stage number="2"><PolesZeros><InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits><PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType><NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency></PolesZeros><StageGain><Value>1000</Value><Frequency>10</Frequency></StageGain></Stage>
</Response></Channel>"#)
        }).collect::<String>();
        format!(r#"<Station code="{station}" startDate="2016-01-01T00:00:00Z"><Latitude>{latitude}</Latitude><Longitude>{longitude}</Longitude><Elevation>100</Elevation><Site><Name>Authored regional fixture</Name></Site>{channels}</Station>"#)
    }).collect::<String>();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2"><Source>{source}</Source><Created>2017-01-01T00:00:00Z</Created><Network code="XF" startDate="2016-01-01T00:00:00Z">{stations}</Network></FDSNStationXML>"#
    )
}

#[allow(
    dead_code,
    reason = "only the receiver integration tests consume this shared fixture"
)]
pub fn metadata_with_triplet_epochs(
    station: &str,
    seconds: u8,
    open_final_epoch: bool,
) -> Result<String, Box<dyn Error>> {
    let template = metadata_for_stations(
        "2000",
        "authored one-document receiver epochs",
        [(station, (34.0, -118.0))],
    );
    let (prefix, channels) = template.split_once("<Channel ").ok_or("channel prefix")?;
    let (channels, suffix) = channels.rsplit_once("</Channel>").ok_or("channel suffix")?;
    let channels = channels.split("</Channel><Channel ").collect::<Vec<_>>();
    assert_eq!(channels.len(), CHANNELS.len());
    let date = |seconds: u8| format!("2017-01-10T00:{:02}:{:02}Z", seconds / 60, seconds % 60);
    let mut xml = prefix.to_owned();
    for second in 0..seconds {
        let mut segment = format!(r#"startDate="{}""#, date(second));
        if !open_final_epoch || second + 1 < seconds {
            segment.push_str(&format!(r#" endDate="{}""#, date(second + 1)));
        }
        for template in &channels {
            xml.push_str("<Channel ");
            xml.push_str(&template.replacen(r#"startDate="2016-01-01T00:00:00Z""#, &segment, 1));
            xml.push_str("</Channel>");
        }
    }
    xml.push_str(suffix);
    Ok(xml)
}

/// Authored registered PASC MiniSEED 2 input with the original count-domain pulse.
#[allow(
    dead_code,
    reason = "registered regional fixtures select this input explicitly"
)]
pub fn qualified_count_packet(
    channel: &str,
    second: u8,
    seq: u64,
) -> Result<Vec<u8>, Box<dyn Error>> {
    qualified_count_packet_on_grid(channel, second, 0, 93, 100, seq)
}

pub fn qualified_count_packet_on_grid(
    channel: &str,
    second: u8,
    nanosecond: u32,
    microseconds: i8,
    samples: usize,
    seq: u64,
) -> Result<Vec<u8>, Box<dyn Error>> {
    // A separate high-amplitude packet requires a Steim frame count outside
    // the admitted secondary domain. Preserve that refusal as well as a
    // resolvable onset under the unchanged detector configuration.
    let scale = match second {
        16 | 39 => 4,
        20 => 1000,
        _ => 1,
    };
    let signal = (0..samples)
        .map(|i| scale * ([1, 3, 5, 2, -1, -3, -5, -2][i % 8]))
        .collect();
    qualified_count_samples_on_grid(channel, second, nanosecond, microseconds, signal, seq)
}

/// Authored registered PASC MiniSEED 2 input carrying exactly these counts.
#[allow(
    dead_code,
    reason = "only tests that author their own count values use this builder"
)]
pub fn qualified_count_samples_on_grid(
    channel: &str,
    second: u8,
    nanosecond: u32,
    microseconds: i8,
    signal: Vec<i32>,
    seq: u64,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut m = MseedRecord::new()
        .with_nslc("CI", "PASC", "00", channel)
        .with_start_time(NanoTime {
            year: 2017,
            day: 10,
            hour: 0,
            minute: 0,
            second,
            nanosecond,
        })
        .with_sample_rate(100.0)
        .with_encoding(EncodingFormat::Steim2)
        .with_samples(Samples::Int(signal))
        .with_record_length(512)
        .with_clock_locked(true)
        .with_timing_quality(100);
    m.byte_order = ByteOrder::Big;
    let mut payload = encode(&m)?;
    assert_eq!(&payload[56..58], &1001_u16.to_be_bytes());
    payload[61] = microseconds.to_ne_bytes()[0];
    payload[62] = 70;
    payload[63] = u8::try_from(
        payload[64..]
            .chunks_exact(64)
            .filter(|block| block[..4] != [0; 4])
            .count(),
    )?;
    let mut wire = b"SE2D".to_vec();
    wire.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    wire.extend_from_slice(&seq.to_le_bytes());
    wire.push(7);
    wire.extend_from_slice(b"CI_PASC");
    wire.extend_from_slice(&payload);
    Ok(wire)
}
