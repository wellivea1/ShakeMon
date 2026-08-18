//! Source-specific compatibility admission for SCEDC StationXML.
//!
//! SCEDC publishes valid StationXML 1.1 documents with repeated direct
//! `Channel/Type` elements. `stationxml-rs 0.2.4` models that schema element as
//! one optional string, so otherwise valid documents are rejected before the
//! project can validate their responses, units, epochs, and orientations.
//!
//! This adapter preserves the exact provider document and its hash, creates a
//! deterministic decoder-only projection that omits only direct
//! `Channel/Type` elements, and then delegates all scientific metadata
//! admission to the normal bounded StationXML path. Nested `Sensor/Type` and
//! `DataLogger/Type` elements are retained. The projection is evidence and is
//! never represented as the provider's original bytes.

use eew_domain::ContentHash;
use quick_xml::{Reader, Writer, events::Event};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    AdmittedStationXmlSnapshot, StationXmlError, StationXmlLimits, StationXmlSnapshotProvenance,
    admit_stationxml,
};

/// Stable identity of the narrow SCEDC decoder compatibility projection.
pub const SCEDC_STATIONXML_COMPATIBILITY_IDENTITY: &str =
    "eew-ingest/scedc-channel-type-compatibility-projection/1";

/// An admitted SCEDC snapshot retaining both authoritative source bytes and the
/// exact decoder-input identity.
#[derive(Clone, Debug)]
pub struct ScedcStationXmlSnapshot {
    original_document: Box<[u8]>,
    original_sha256: ContentHash,
    decoder_input_sha256: ContentHash,
    omitted_channel_type_elements: usize,
    admitted: AdmittedStationXmlSnapshot,
}

impl ScedcStationXmlSnapshot {
    /// Exact provider bytes. These remain authoritative for provenance.
    #[must_use]
    pub fn original_document(&self) -> &[u8] {
        &self.original_document
    }

    /// SHA-256 of the exact provider document.
    #[must_use]
    pub const fn original_sha256(&self) -> ContentHash {
        self.original_sha256
    }

    /// SHA-256 of the deterministic decoder-only projection.
    #[must_use]
    pub const fn decoder_input_sha256(&self) -> ContentHash {
        self.decoder_input_sha256
    }

    /// Number of direct `Channel/Type` elements omitted from decoder input.
    #[must_use]
    pub const fn omitted_channel_type_elements(&self) -> usize {
        self.omitted_channel_type_elements
    }

    /// Scientific metadata admitted by the ordinary bounded StationXML path.
    #[must_use]
    pub const fn admitted(&self) -> &AdmittedStationXmlSnapshot {
        &self.admitted
    }

    /// Stable compatibility-transform identity.
    #[must_use]
    pub const fn compatibility_identity(&self) -> &'static str {
        SCEDC_STATIONXML_COMPATIBILITY_IDENTITY
    }
}

/// SCEDC compatibility-admission failures.
#[derive(Debug, Error)]
pub enum ScedcStationXmlError {
    /// The compatibility projection could not be constructed without ambiguity.
    #[error("SCEDC StationXML compatibility projection failed: {reason}")]
    Projection { reason: String },
    /// The normal bounded StationXML path rejected the projected document.
    #[error(transparent)]
    Admission(#[from] StationXmlError),
}

/// Admits an SCEDC StationXML document while retaining exact source provenance.
pub fn admit_scedc_stationxml(
    document: &[u8],
    provenance: StationXmlSnapshotProvenance,
    limits: StationXmlLimits,
) -> Result<ScedcStationXmlSnapshot, ScedcStationXmlError> {
    if document.is_empty() {
        return Err(StationXmlError::Empty.into());
    }
    if document.len() > limits.config().max_document_bytes {
        return Err(StationXmlError::DocumentTooLarge {
            actual: document.len(),
            maximum: limits.config().max_document_bytes,
        }
        .into());
    }

    let (decoder_input, omitted_channel_type_elements) = project_channel_types(document, limits)?;
    if decoder_input.len() > limits.config().max_document_bytes {
        return Err(ScedcStationXmlError::Projection {
            reason: "decoder projection exceeds the configured document bound".to_owned(),
        });
    }

    let original_sha256 = content_hash(document);
    let decoder_input_sha256 = content_hash(&decoder_input);
    let admitted = admit_stationxml(&decoder_input, provenance, limits)?;

    Ok(ScedcStationXmlSnapshot {
        original_document: document.to_vec().into_boxed_slice(),
        original_sha256,
        decoder_input_sha256,
        omitted_channel_type_elements,
        admitted,
    })
}

fn content_hash(bytes: &[u8]) -> ContentHash {
    ContentHash::from_bytes(Sha256::digest(bytes).into())
}

/// Omits only direct children named `Type` whose direct parent is `Channel`.
fn project_channel_types(
    document: &[u8],
    limits: StationXmlLimits,
) -> Result<(Vec<u8>, usize), ScedcStationXmlError> {
    let mut reader = Reader::from_reader(document);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Vec::with_capacity(document.len()));
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut omitted_depth: Option<usize> = None;
    let mut omitted_count = 0_usize;
    let mut omitted_value = Vec::new();
    let mut element_count = 0_usize;
    let config = limits.config();

    loop {
        let event = reader
            .read_event()
            .map_err(|source| projection_error(format!("read XML event: {source}")))?;
        match event {
            Event::Start(start) => {
                element_count = element_count
                    .checked_add(1)
                    .ok_or_else(|| projection_error("XML element counter overflow"))?;
                if element_count > config.max_elements {
                    return Err(projection_error(
                        "XML element count exceeds the configured bound",
                    ));
                }
                let next_depth = stack
                    .len()
                    .checked_add(1)
                    .ok_or_else(|| projection_error("XML depth counter overflow"))?;
                if next_depth > config.max_depth {
                    return Err(projection_error("XML depth exceeds the configured bound"));
                }
                let local = start.local_name().as_ref().to_vec();
                if omitted_depth.is_some() {
                    return Err(projection_error(
                        "direct Channel/Type contains nested markup rather than simple text",
                    ));
                }
                let direct_channel_type = local.as_slice() == b"Type"
                    && stack
                        .last()
                        .is_some_and(|parent| parent.as_slice() == b"Channel");
                stack.push(local);
                if direct_channel_type {
                    omitted_count = omitted_count
                        .checked_add(1)
                        .ok_or_else(|| projection_error("omitted Channel/Type counter overflow"))?;
                    omitted_value.clear();
                    omitted_depth = Some(stack.len());
                } else {
                    writer
                        .write_event(Event::Start(start.into_owned()))
                        .map_err(|source| projection_error(format!("write XML event: {source}")))?;
                }
            }
            Event::Empty(empty) => {
                element_count = element_count
                    .checked_add(1)
                    .ok_or_else(|| projection_error("XML element counter overflow"))?;
                if element_count > config.max_elements {
                    return Err(projection_error(
                        "XML element count exceeds the configured bound",
                    ));
                }
                let next_depth = stack
                    .len()
                    .checked_add(1)
                    .ok_or_else(|| projection_error("XML depth counter overflow"))?;
                if next_depth > config.max_depth {
                    return Err(projection_error("XML depth exceeds the configured bound"));
                }
                if omitted_depth.is_some() {
                    return Err(projection_error(
                        "direct Channel/Type contains nested markup rather than simple text",
                    ));
                }
                let local = empty.local_name();
                let direct_channel_type = local.as_ref() == b"Type"
                    && stack
                        .last()
                        .is_some_and(|parent| parent.as_slice() == b"Channel");
                if direct_channel_type {
                    return Err(projection_error(
                        "direct Channel/Type is empty rather than an allowed classification",
                    ));
                } else {
                    writer
                        .write_event(Event::Empty(empty.into_owned()))
                        .map_err(|source| projection_error(format!("write XML event: {source}")))?;
                }
            }
            Event::End(end) => {
                let local = end.local_name().as_ref().to_vec();
                let depth = stack.len();
                let opened = stack.pop().ok_or_else(|| {
                    projection_error("encountered a closing element without an open element")
                })?;
                if opened != local {
                    return Err(projection_error("XML element stack is not properly nested"));
                }
                if omitted_depth == Some(depth) {
                    validate_channel_type(&omitted_value)?;
                    omitted_value.clear();
                    omitted_depth = None;
                } else {
                    if omitted_depth.is_some() {
                        return Err(projection_error(
                            "direct Channel/Type ended through nested markup",
                        ));
                    }
                    writer
                        .write_event(Event::End(end.into_owned()))
                        .map_err(|source| projection_error(format!("write XML event: {source}")))?;
                }
            }
            Event::Text(text) if omitted_depth.is_some() => {
                omitted_value.extend_from_slice(text.as_ref());
            }
            Event::CData(text) if omitted_depth.is_some() => {
                omitted_value.extend_from_slice(text.as_ref());
            }
            Event::Comment(_) if omitted_depth.is_some() => {}
            Event::Eof => {
                if omitted_depth.is_some() || !stack.is_empty() {
                    return Err(projection_error("XML document ended with open elements"));
                }
                break;
            }
            other => {
                if omitted_depth.is_some() {
                    return Err(projection_error(
                        "direct Channel/Type contains a non-text XML construct",
                    ));
                }
                writer
                    .write_event(other.into_owned())
                    .map_err(|source| projection_error(format!("write XML event: {source}")))?;
            }
        }
    }

    Ok((writer.into_inner(), omitted_count))
}

fn validate_channel_type(value: &[u8]) -> Result<(), ScedcStationXmlError> {
    if value.contains(&b'&') {
        return Err(projection_error(
            "direct Channel/Type uses an entity rather than a literal classification",
        ));
    }
    let value = std::str::from_utf8(value)
        .map_err(|_| projection_error("direct Channel/Type is not UTF-8"))?
        .trim();
    if !matches!(
        value,
        "TRIGGERED" | "CONTINUOUS" | "HEALTH" | "GEOPHYSICAL" | "WEATHER" | "FLAG" | "SYNTHESIZED"
    ) {
        return Err(projection_error(format!(
            "direct Channel/Type classification {value:?} is outside the FDSN vocabulary"
        )));
    }
    Ok(())
}

fn projection_error(reason: impl Into<String>) -> ScedcStationXmlError {
    ScedcStationXmlError::Projection {
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{SCEDC_STATIONXML_COMPATIBILITY_IDENTITY, project_channel_types};

    #[test]
    fn repeated_direct_channel_types_are_omitted_but_sensor_type_is_retained()
    -> Result<(), Box<dyn std::error::Error>> {
        let document = br#"<?xml version="1.0"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.1">
<Source>SCEDC</Source><Created>2017-01-12T00:00:00Z</Created>
<Network code="CI"><Station code="PASC"><Latitude>34</Latitude><Longitude>-118</Longitude>
<Elevation>1</Elevation><Site><Name>PASC</Name></Site>
<Channel code="HHZ" locationCode="00"><Latitude>34</Latitude><Longitude>-118</Longitude>
<Elevation>1</Elevation><Depth>0</Depth><Azimuth>0</Azimuth><Dip>-90</Dip>
<Type>CONTINUOUS</Type><Type>GEOPHYSICAL</Type><SampleRate>100</SampleRate>
<Sensor><Type>STS-2</Type></Sensor></Channel></Station></Network></FDSNStationXML>"#;
        let (projected, omitted) =
            project_channel_types(document, crate::StationXmlLimits::default())?;
        let projected = String::from_utf8(projected)?;
        assert_eq!(omitted, 2);
        assert!(!projected.contains("<Type>CONTINUOUS</Type>"));
        assert!(!projected.contains("<Type>GEOPHYSICAL</Type>"));
        assert!(projected.contains("<Sensor><Type>STS-2</Type></Sensor>"));
        assert_eq!(
            SCEDC_STATIONXML_COMPATIBILITY_IDENTITY,
            "eew-ingest/scedc-channel-type-compatibility-projection/1"
        );
        Ok(())
    }

    #[test]
    fn nested_markup_in_direct_channel_type_is_rejected() {
        let document =
            br#"<FDSNStationXML><Channel><Type><Name>x</Name></Type></Channel></FDSNStationXML>"#;
        assert!(project_channel_types(document, crate::StationXmlLimits::default()).is_err());
    }

    #[test]
    fn invalid_direct_channel_type_is_not_silently_discarded() {
        let document =
            br#"<FDSNStationXML><Channel><Type>NOT-A-TYPE</Type></Channel></FDSNStationXML>"#;
        assert!(project_channel_types(document, crate::StationXmlLimits::default()).is_err());
    }

    #[test]
    fn non_channel_type_elements_are_not_removed() -> Result<(), Box<dyn std::error::Error>> {
        let document = br#"<FDSNStationXML><Sensor><Type>x</Type></Sensor></FDSNStationXML>"#;
        let (projected, omitted) =
            project_channel_types(document, crate::StationXmlLimits::default())?;
        assert_eq!(omitted, 0);
        assert_eq!(projected.as_slice(), document);
        Ok(())
    }
}
