use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml};

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let (Ok(provider), Ok(endpoint), Ok(session), Ok(retrieved)) = (
        ProviderId::new("fuzz-provider"),
        EndpointId::new("fuzz-endpoint"),
        TransportSessionId::new("fuzz-session"),
        UtcTimestamp::from_unix_nanos(1),
    ) else {
        return;
    };
    let Ok(provenance) = StationXmlSnapshotProvenance::new(
        provider,
        endpoint,
        session,
        ServerReceiptTimestamp::new(retrieved),
        "https://fuzz.invalid/station.xml",
    ) else {
        return;
    };
    let _result = admit_stationxml(data, provenance, StationXmlLimits::default());
}
