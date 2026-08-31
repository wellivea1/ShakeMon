use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    env, fs,
    fs::OpenOptions,
    io::Write,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    ACCEPT, ACCEPT_ENCODING, CONNECT_TIMEOUT_NS, HttpEvidence, LiveClock, LiveRequest,
    MAXIMUM_HEADER_BYTES, MAXIMUM_HEADER_FIELDS, READ_WRITE_TIMEOUT_NS, SystemLiveClock, https,
    read_clock, request_target,
};
use crate::provider_audit::inventory_compare::parser::{
    FdsnErrorDiagnostic, InventoryRow, ParseLimits, channel_family, normalize_fdsn_error,
    parse_channel_text, validate_inventory_row,
};
use crate::provider_audit::inventory_compare::{
    Arguments, COMPARISON_VERDICT, CompareError, EVIDENCE_CLASS, ExpectedCandidate, GitState,
    MAXIMUM_LINE_BYTES, MAXIMUM_OBSERVATION_BYTES, MAXIMUM_REGISTRATION_BYTES,
    REGISTERED_CHANNEL_FAMILIES, format_utc,
    http1::{ParsedResponse, ResponseLimits, parse_response_bytes},
    normalized_rows_sha256, read_bounded_file, read_git_state, require_json_bool,
    require_json_string, require_json_u64, sha256_hex, summarize_rows, validate_commit_identifier,
    validate_new_output,
};
use crate::{
    TaskError,
    parser_caller_limits::{
        SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS as MAXIMUM_ROWS_PER_RESPONSE,
        SELECTED_STANDARD_MAXIMUM_RESPONSE_BYTES as MAXIMUM_RESPONSE_BYTES_PER_REQUEST,
    },
};

pub(super) const REGISTRATION_PATH: &str =
    "internal/audits/2026-08-13-two-region-inventory-comparison-registration-v3.json";
pub(super) const REGISTRATION_PATH_V4: &str =
    "internal/audits/2026-08-13-two-region-inventory-comparison-registration-v4.json";
const REGISTRATION_SHA256: &str =
    "7306433fb84c80def4b4a7cb35b4546e6f6fe776ff9332378b1fcbc872ef94c5";
const REGISTRATION_SHA256_V4: &str =
    "339107fd8256c7bc1d73f07a12cb049ebd633d3f778713fd830a6631e3d61b4b";
const REGISTRATION_SCHEMA_VERSION: &str = "eew.region-inventory-comparison-registration/3";
const REGISTRATION_SCHEMA_VERSION_V4: &str = "eew.region-inventory-comparison-registration/4";
const REGISTRATION_ID: &str =
    "iteration-0-geonet-nz-geofon-cx-split-inventory-comparison-2026-08-13";
const REGISTRATION_ID_V4: &str =
    "iteration-0-geonet-nz-geofon-cx-fdsn-compatible-split-inventory-comparison-2026-08-13";
const PROTOCOL_VERSION: &str = "eew.region-inventory-comparison-protocol/3";
const PROTOCOL_VERSION_V4: &str = "eew.region-inventory-comparison-protocol/4";
const OBSERVATION_SCHEMA_VERSION: &str = "eew.region-inventory-comparison-observation/3";
const OBSERVATION_SCHEMA_VERSION_V4: &str = "eew.region-inventory-comparison-observation/4";
const LIVE_EXECUTION_MODE: &str = "live_provider_metadata_split_inventory_only";
const LIVE_EXECUTION_MODE_V4: &str = "live_provider_metadata_fdsn_compatible_split_inventory_only";
const FIXTURE_EXECUTION_MODE: &str = "synthetic_split_fixture";
const FIXTURE_EXECUTION_MODE_V4: &str = "synthetic_fdsn_compatible_split_fixture";
const LIVE_OUTPUT_PATH: &str =
    "internal/evidence/reports/2026-08-13-two-region-inventory-comparison-live-v3.json";
const LIVE_OUTPUT_PATH_V4: &str =
    "internal/evidence/reports/2026-08-13-two-region-inventory-comparison-live-v4.json";
const FIXTURE_OUTPUT_PATH: &str =
    "internal/evidence/reports/2026-08-13-two-region-inventory-comparison-split-fixture-v3.json";
const FIXTURE_OUTPUT_PATH_V4: &str =
    "internal/evidence/reports/2026-08-13-two-region-inventory-comparison-split-fixture-v4.json";
const SOURCE_REVIEW_PATH: &str =
    "internal/evidence/reports/2026-08-13-provider-source-recheck-v3.json";
const SOURCE_REVIEW_PATH_V4: &str =
    "internal/evidence/reports/2026-08-13-provider-source-recheck-v4.json";
const IMPLEMENTATION_EVIDENCE_PATH_V4: &str =
    "internal/evidence/reports/2026-08-13-fdsn-successor-v4-implementation.json";
const SOURCE_REVIEW_SCHEMA_VERSION: &str = "eew.provider-source-recheck/1";
const SOURCE_REVIEW_CLAIM_BOUNDARY: &str = "official documentation recheck only; no provider permission, waveform right, service guarantee, scientific qualification, region selection, or warning capability is established";
const MAXIMUM_SOURCE_REVIEW_BYTES: u64 = 131_072;
const MAXIMUM_IMPLEMENTATION_EVIDENCE_BYTES: u64 = 131_072;
const MAXIMUM_DEPENDENCY_CONTRACT_BYTES: u64 = 1_048_576;
const SUCCESSOR_SOURCE_PATH: &str = "xtask/src/provider_audit/inventory_compare/live/successor.rs";
const ROOT_MANIFEST_SHA256: &str =
    "9cf0443b3986971afe3fe5e5cba3bf86502e8453a674ecffcd1260fc5dc041da";
const CARGO_LOCK_SHA256: &str = "bab0080c3de55c1ba347a7037d98c84e4e4aaf04258e669ca1781b534654a0a7";
const XTASK_MANIFEST_SHA256: &str =
    "a0934ad5cf3f8a09c3b5c567bc07ac705d5b85f024710b2200773a4e5b047a52";
const ROOT_MANIFEST_SHA256_V4: &str =
    "8860123223cf2adff96d170756002e289db74dbd3a385898052374b6927274d3";
const XTASK_MANIFEST_SHA256_V4: &str =
    "d5252229512af32a8abf5ac73e5f2cce26131c80667a9cd46c513fab89c5c9f7";
const DEPENDENCY_CONTRACT_FILES: [DependencyContractFile<'static>; 3] = [
    DependencyContractFile {
        path: "Cargo.toml",
        expected_sha256: ROOT_MANIFEST_SHA256,
    },
    DependencyContractFile {
        path: "Cargo.lock",
        expected_sha256: CARGO_LOCK_SHA256,
    },
    DependencyContractFile {
        path: "xtask/Cargo.toml",
        expected_sha256: XTASK_MANIFEST_SHA256,
    },
];
const DEPENDENCY_CONTRACT_FILES_V4: [DependencyContractFile<'static>; 3] = [
    DependencyContractFile {
        path: "Cargo.toml",
        expected_sha256: ROOT_MANIFEST_SHA256_V4,
    },
    DependencyContractFile {
        path: "Cargo.lock",
        expected_sha256: CARGO_LOCK_SHA256,
    },
    DependencyContractFile {
        path: "xtask/Cargo.toml",
        expected_sha256: XTASK_MANIFEST_SHA256_V4,
    },
];
const MAXIMUM_RESPONSE_BYTES_PER_CANDIDATE: u64 = 8_388_608;
const MAXIMUM_TOTAL_RESPONSE_BYTES: u64 = 16_777_216;
const MAXIMUM_ROWS_PER_CANDIDATE: usize = 50_000;
const MAXIMUM_ERROR_INPUT_BYTES: usize = 16_384;
const MAXIMUM_ERROR_REASON_BYTES: usize = 160;
const CANDIDATE_DEADLINE_NS: u64 = 45_000_000_000;
const TOTAL_DEADLINE_NS: u64 = 90_000_000_000;
const REFERENCE_START: &str = "2026-08-12T00:00:00Z";
const REFERENCE_END: &str = "2026-08-13T00:00:00Z";
const FIXTURE_UTC: &str = "2026-08-13T04:30:00Z";
const USER_AGENT_V3: &str = "eew-iteration0-inventory-compare/0.3";
const USER_AGENT_V4: &str = "eew-iteration0-inventory-compare/0.4";

#[derive(Debug, Clone, Copy)]
struct RequestSpec {
    request_id: &'static str,
    channel_family: &'static str,
    fixture_path: &'static str,
    expected: ExpectedCandidate,
}

#[derive(Debug, Clone, Copy)]
struct CandidateSpec {
    candidate_id: &'static str,
    provider: &'static str,
    network: &'static str,
    request_start: usize,
    request_end: usize,
}

#[derive(Debug, Clone, Copy)]
struct DependencyContractFile<'a> {
    path: &'a str,
    expected_sha256: &'a str,
}

const CANDIDATES: [CandidateSpec; 2] = [
    CandidateSpec {
        candidate_id: "aotearoa_new_zealand_geonet_nrt",
        provider: "GeoNet",
        network: "NZ",
        request_start: 0,
        request_end: 4,
    },
    CandidateSpec {
        candidate_id: "northern_chile_ipoc_geofon",
        provider: "GEOFON Data Centre",
        network: "CX",
        request_start: 4,
        request_end: 8,
    },
];

const REQUESTS: [RequestSpec; 8] = [
    RequestSpec {
        request_id: "geonet_nz_bh",
        channel_family: "BH?",
        fixture_path: "tests/fixtures/inventory-compare/v3/geonet-nz-bh.txt",
        expected: ExpectedCandidate {
            candidate_id: "aotearoa_new_zealand_geonet_nrt",
            provider: "GeoNet",
            network: "NZ",
            host: "service-nrt.geonet.org.nz",
            url: "https://service-nrt.geonet.org.nz/fdsnws/station/1/query?network=NZ&channel=BH%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "b436261d30ddf2cab83f4453ad751d000ce9ee79da4683ad7b534ff7b65aa884",
            fixture_path: "tests/fixtures/inventory-compare/v3/geonet-nz-bh.txt",
        },
    },
    RequestSpec {
        request_id: "geonet_nz_hh",
        channel_family: "HH?",
        fixture_path: "tests/fixtures/inventory-compare/v3/geonet-nz-hh.txt",
        expected: ExpectedCandidate {
            candidate_id: "aotearoa_new_zealand_geonet_nrt",
            provider: "GeoNet",
            network: "NZ",
            host: "service-nrt.geonet.org.nz",
            url: "https://service-nrt.geonet.org.nz/fdsnws/station/1/query?network=NZ&channel=HH%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "6f6b4c22a02b51ecfb21e4a25cab3142180be015873799cfcc6b7d10b4cfab31",
            fixture_path: "tests/fixtures/inventory-compare/v3/geonet-nz-hh.txt",
        },
    },
    RequestSpec {
        request_id: "geonet_nz_bn",
        channel_family: "BN?",
        fixture_path: "tests/fixtures/inventory-compare/v3/geonet-nz-bn.txt",
        expected: ExpectedCandidate {
            candidate_id: "aotearoa_new_zealand_geonet_nrt",
            provider: "GeoNet",
            network: "NZ",
            host: "service-nrt.geonet.org.nz",
            url: "https://service-nrt.geonet.org.nz/fdsnws/station/1/query?network=NZ&channel=BN%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "50dcebf7d31e27ae5a998079b3bb7ec64c353a770b484bb8c44fb734d68dfc92",
            fixture_path: "tests/fixtures/inventory-compare/v3/geonet-nz-bn.txt",
        },
    },
    RequestSpec {
        request_id: "geonet_nz_hn",
        channel_family: "HN?",
        fixture_path: "tests/fixtures/inventory-compare/v3/geonet-nz-hn.txt",
        expected: ExpectedCandidate {
            candidate_id: "aotearoa_new_zealand_geonet_nrt",
            provider: "GeoNet",
            network: "NZ",
            host: "service-nrt.geonet.org.nz",
            url: "https://service-nrt.geonet.org.nz/fdsnws/station/1/query?network=NZ&channel=HN%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "aaec350d67532efd8000b7b04639e720dd6ad4f9e8b34fe3d7eea3f05cabab21",
            fixture_path: "tests/fixtures/inventory-compare/v3/geonet-nz-hn.txt",
        },
    },
    RequestSpec {
        request_id: "geofon_cx_bh",
        channel_family: "BH?",
        fixture_path: "tests/fixtures/inventory-compare/v3/geofon-cx-bh.txt",
        expected: ExpectedCandidate {
            candidate_id: "northern_chile_ipoc_geofon",
            provider: "GEOFON Data Centre",
            network: "CX",
            host: "geofon.gfz.de",
            url: "https://geofon.gfz.de/fdsnws/station/1/query?network=CX&channel=BH%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "6593774707bdc3ca6c3e27c24cbe82b8bcb10867c93a31f769daa2f12cdf55bb",
            fixture_path: "tests/fixtures/inventory-compare/v3/geofon-cx-bh.txt",
        },
    },
    RequestSpec {
        request_id: "geofon_cx_hh",
        channel_family: "HH?",
        fixture_path: "tests/fixtures/inventory-compare/v3/geofon-cx-hh.txt",
        expected: ExpectedCandidate {
            candidate_id: "northern_chile_ipoc_geofon",
            provider: "GEOFON Data Centre",
            network: "CX",
            host: "geofon.gfz.de",
            url: "https://geofon.gfz.de/fdsnws/station/1/query?network=CX&channel=HH%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "5fe231afae9db5442108ccafdff4694fbc66166c61b0ccce937beeca8e903d47",
            fixture_path: "tests/fixtures/inventory-compare/v3/geofon-cx-hh.txt",
        },
    },
    RequestSpec {
        request_id: "geofon_cx_bn",
        channel_family: "BN?",
        fixture_path: "tests/fixtures/inventory-compare/v3/geofon-cx-bn.txt",
        expected: ExpectedCandidate {
            candidate_id: "northern_chile_ipoc_geofon",
            provider: "GEOFON Data Centre",
            network: "CX",
            host: "geofon.gfz.de",
            url: "https://geofon.gfz.de/fdsnws/station/1/query?network=CX&channel=BN%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "f24574f175301bd347ab11268716ce31c7307e98e99b8309e0584c671befec12",
            fixture_path: "tests/fixtures/inventory-compare/v3/geofon-cx-bn.txt",
        },
    },
    RequestSpec {
        request_id: "geofon_cx_hn",
        channel_family: "HN?",
        fixture_path: "tests/fixtures/inventory-compare/v3/geofon-cx-hn.txt",
        expected: ExpectedCandidate {
            candidate_id: "northern_chile_ipoc_geofon",
            provider: "GEOFON Data Centre",
            network: "CX",
            host: "geofon.gfz.de",
            url: "https://geofon.gfz.de/fdsnws/station/1/query?network=CX&channel=HN%3F&starttime=2026-08-12T00%3A00%3A00Z&endtime=2026-08-13T00%3A00%3A00Z&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "20a4c056148128c3bfbdc0280e511f356111e3b84633797832bd5d990267413d",
            fixture_path: "tests/fixtures/inventory-compare/v3/geofon-cx-hn.txt",
        },
    },
];

const REQUESTS_V4: [RequestSpec; 8] = [
    RequestSpec {
        request_id: "geonet_nz_bh",
        channel_family: "BH?",
        fixture_path: "tests/fixtures/inventory-compare/v4/geonet-nz-bh.txt",
        expected: ExpectedCandidate {
            candidate_id: "aotearoa_new_zealand_geonet_nrt",
            provider: "GeoNet",
            network: "NZ",
            host: "service-nrt.geonet.org.nz",
            url: "https://service-nrt.geonet.org.nz/fdsnws/station/1/query?network=NZ&channel=BH%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "562525987d2644ee7a40b486598af180abb61a1b5cfc5490197a935091ab50ce",
            fixture_path: "tests/fixtures/inventory-compare/v4/geonet-nz-bh.txt",
        },
    },
    RequestSpec {
        request_id: "geonet_nz_hh",
        channel_family: "HH?",
        fixture_path: "tests/fixtures/inventory-compare/v4/geonet-nz-hh.txt",
        expected: ExpectedCandidate {
            candidate_id: "aotearoa_new_zealand_geonet_nrt",
            provider: "GeoNet",
            network: "NZ",
            host: "service-nrt.geonet.org.nz",
            url: "https://service-nrt.geonet.org.nz/fdsnws/station/1/query?network=NZ&channel=HH%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "5b3075c99bcf6a8eb25cc8336aea6f166489534014a27b83f38b9e15b74bbc53",
            fixture_path: "tests/fixtures/inventory-compare/v4/geonet-nz-hh.txt",
        },
    },
    RequestSpec {
        request_id: "geonet_nz_bn",
        channel_family: "BN?",
        fixture_path: "tests/fixtures/inventory-compare/v4/geonet-nz-bn.txt",
        expected: ExpectedCandidate {
            candidate_id: "aotearoa_new_zealand_geonet_nrt",
            provider: "GeoNet",
            network: "NZ",
            host: "service-nrt.geonet.org.nz",
            url: "https://service-nrt.geonet.org.nz/fdsnws/station/1/query?network=NZ&channel=BN%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "610a08d43582c4baa43d2204a4d4957672f12b0403ecaa819b7ec46551546458",
            fixture_path: "tests/fixtures/inventory-compare/v4/geonet-nz-bn.txt",
        },
    },
    RequestSpec {
        request_id: "geonet_nz_hn",
        channel_family: "HN?",
        fixture_path: "tests/fixtures/inventory-compare/v4/geonet-nz-hn.txt",
        expected: ExpectedCandidate {
            candidate_id: "aotearoa_new_zealand_geonet_nrt",
            provider: "GeoNet",
            network: "NZ",
            host: "service-nrt.geonet.org.nz",
            url: "https://service-nrt.geonet.org.nz/fdsnws/station/1/query?network=NZ&channel=HN%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "bbc8c446ac49139b6a3225e5cfebfe32dc678539e42d53e35851a4e78e2f99e3",
            fixture_path: "tests/fixtures/inventory-compare/v4/geonet-nz-hn.txt",
        },
    },
    RequestSpec {
        request_id: "geofon_cx_bh",
        channel_family: "BH?",
        fixture_path: "tests/fixtures/inventory-compare/v4/geofon-cx-bh.txt",
        expected: ExpectedCandidate {
            candidate_id: "northern_chile_ipoc_geofon",
            provider: "GEOFON Data Centre",
            network: "CX",
            host: "geofon.gfz.de",
            url: "https://geofon.gfz.de/fdsnws/station/1/query?network=CX&channel=BH%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "e89e99efe2d9093228ae5a7f85348f595c3d543643ee0ebcf7ce4b2ef85f579b",
            fixture_path: "tests/fixtures/inventory-compare/v4/geofon-cx-bh.txt",
        },
    },
    RequestSpec {
        request_id: "geofon_cx_hh",
        channel_family: "HH?",
        fixture_path: "tests/fixtures/inventory-compare/v4/geofon-cx-hh.txt",
        expected: ExpectedCandidate {
            candidate_id: "northern_chile_ipoc_geofon",
            provider: "GEOFON Data Centre",
            network: "CX",
            host: "geofon.gfz.de",
            url: "https://geofon.gfz.de/fdsnws/station/1/query?network=CX&channel=HH%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "f126ba01c9b337846a1428102cead419b8115969d783c13f9a96d81826dff07f",
            fixture_path: "tests/fixtures/inventory-compare/v4/geofon-cx-hh.txt",
        },
    },
    RequestSpec {
        request_id: "geofon_cx_bn",
        channel_family: "BN?",
        fixture_path: "tests/fixtures/inventory-compare/v4/geofon-cx-bn.txt",
        expected: ExpectedCandidate {
            candidate_id: "northern_chile_ipoc_geofon",
            provider: "GEOFON Data Centre",
            network: "CX",
            host: "geofon.gfz.de",
            url: "https://geofon.gfz.de/fdsnws/station/1/query?network=CX&channel=BN%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "1ac23252f9800d3a89cdf1c43834df86a2373ff7003b29b4e8594453bac42b88",
            fixture_path: "tests/fixtures/inventory-compare/v4/geofon-cx-bn.txt",
        },
    },
    RequestSpec {
        request_id: "geofon_cx_hn",
        channel_family: "HN?",
        fixture_path: "tests/fixtures/inventory-compare/v4/geofon-cx-hn.txt",
        expected: ExpectedCandidate {
            candidate_id: "northern_chile_ipoc_geofon",
            provider: "GEOFON Data Centre",
            network: "CX",
            host: "geofon.gfz.de",
            url: "https://geofon.gfz.de/fdsnws/station/1/query?network=CX&channel=HN%3F&starttime=2026-08-12T00%3A00%3A00&endtime=2026-08-13T00%3A00%3A00&level=channel&includerestricted=false&format=text&nodata=204",
            request_sha256: "de1f032d97d42abb195c521c8dfbb7388556e1a1624c55af8998436755ff820f",
            fixture_path: "tests/fixtures/inventory-compare/v4/geofon-cx-hn.txt",
        },
    },
];

#[derive(Debug, Clone, Copy)]
struct ExpectedSourceDocument {
    url: &'static str,
    registered_sha256: &'static str,
}

const EXPECTED_SOURCE_DOCUMENTS: [ExpectedSourceDocument; 8] = [
    ExpectedSourceDocument {
        url: "https://www.geonet.org.nz/data/access/FDSN",
        registered_sha256: "a9c2a24363d86f1a97b06c6e067d81fd239b404162ec90d788daa1610b86b0c6",
    },
    ExpectedSourceDocument {
        url: "https://www.geonet.org.nz/policy",
        registered_sha256: "f1bf8874d55d97013cba87d5623f840630676ad2797ecb80fe7f4250e4743b58",
    },
    ExpectedSourceDocument {
        url: "https://www.geonet.org.nz/data/types/seismic_waveforms",
        registered_sha256: "ed92b53ff7191d9e78ccdd694741fec8355e581892f4baea91b97fe5f2359d1f",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/waveform/webservices/fdsnws.php",
        registered_sha256: "8107a944b070928fa58ef755491e686bfea6df4daa38fc8a0d4b169dcdbbc08b",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/waveform/archive/network.php?ncode=CX",
        registered_sha256: "3b07cbe3b4bf75a95d4b1d79df550453aee7d04d96036a7b4edf39228fe2b36b",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/imprint/",
        registered_sha256: "97c2332b191db9a58e306e90fd6e4352d218a082c9519abb95ac057d30709ee4",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/waveform/seedlink.php",
        registered_sha256: "d3b0c1814d6258e5bcf737f7c773f93643cfc953b626ea888725ad8bbd2ec5de",
    },
    ExpectedSourceDocument {
        url: "https://www.fdsn.org/webservices/",
        registered_sha256: "89114b70bb4eeac35ff65c456b5ba7953cc2ac9d69d21c176a843c467d6ba1df",
    },
];

const EXPECTED_SOURCE_DOCUMENTS_V4: [ExpectedSourceDocument; 10] = [
    ExpectedSourceDocument {
        url: "https://www.geonet.org.nz/data/access/FDSN",
        registered_sha256: "fe8fdd070ddcb14ade6ff41e865ae1a13b3c61fccbfe640dc14303c14a75e613",
    },
    ExpectedSourceDocument {
        url: "https://www.geonet.org.nz/policy",
        registered_sha256: "4ad7b22a0a2825674d0aa12449b954027fa50fd385150024b38ef34cd229c78b",
    },
    ExpectedSourceDocument {
        url: "https://www.geonet.org.nz/data/types/seismic_waveforms",
        registered_sha256: "f4fc59613df17184ce63393610277f40b124325898bb705e12f12f40192a9747",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/waveform/webservices/fdsnws.php",
        registered_sha256: "8107a944b070928fa58ef755491e686bfea6df4daa38fc8a0d4b169dcdbbc08b",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/waveform/archive/network.php?ncode=CX",
        registered_sha256: "3b07cbe3b4bf75a95d4b1d79df550453aee7d04d96036a7b4edf39228fe2b36b",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/imprint/",
        registered_sha256: "97c2332b191db9a58e306e90fd6e4352d218a082c9519abb95ac057d30709ee4",
    },
    ExpectedSourceDocument {
        url: "https://geofon.gfz.de/waveform/seedlink.php",
        registered_sha256: "d3b0c1814d6258e5bcf737f7c773f93643cfc953b626ea888725ad8bbd2ec5de",
    },
    ExpectedSourceDocument {
        url: "https://www.fdsn.org/webservices/",
        registered_sha256: "38cda959629895a6235b9620b226b5885fb518abf5b3828a0a2074bf3b3bb4f7",
    },
    ExpectedSourceDocument {
        url: "https://www.fdsn.org/webservices/FDSN-WS-Specification-Commonalities-1.2.pdf",
        registered_sha256: "4ffbcbebd66db7d75200edcee142e093d1bb48817c0951159567ed266446ca48",
    },
    ExpectedSourceDocument {
        url: "https://www.fdsn.org/webservices/fdsnws-station-1.1.pdf",
        registered_sha256: "159159281b710d58bca826930f9deeedd0d66c0abc40b5e27ea4fadb0a35a755",
    },
];

#[derive(Debug, Clone, Copy)]
struct Lineage {
    label: &'static str,
    registration_path: &'static str,
    registration_sha256: &'static str,
    registration_schema_version: &'static str,
    registration_id: &'static str,
    protocol_version: &'static str,
    observation_schema_version: &'static str,
    live_execution_mode: &'static str,
    fixture_execution_mode: &'static str,
    live_output_path: &'static str,
    fixture_output_path: &'static str,
    source_review_path: &'static str,
    implementation_evidence_path: Option<&'static str>,
    source_review_schema_version: &'static str,
    source_review_claim_boundary: &'static str,
    dependency_contract_files: &'static [DependencyContractFile<'static>],
    reference_start: &'static str,
    reference_end: &'static str,
    fixture_utc: &'static str,
    user_agent: &'static str,
    candidates: &'static [CandidateSpec],
    requests: &'static [RequestSpec],
    expected_source_documents: &'static [ExpectedSourceDocument],
}

const LINEAGE_V3: Lineage = Lineage {
    label: "version-3",
    registration_path: REGISTRATION_PATH,
    registration_sha256: REGISTRATION_SHA256,
    registration_schema_version: REGISTRATION_SCHEMA_VERSION,
    registration_id: REGISTRATION_ID,
    protocol_version: PROTOCOL_VERSION,
    observation_schema_version: OBSERVATION_SCHEMA_VERSION,
    live_execution_mode: LIVE_EXECUTION_MODE,
    fixture_execution_mode: FIXTURE_EXECUTION_MODE,
    live_output_path: LIVE_OUTPUT_PATH,
    fixture_output_path: FIXTURE_OUTPUT_PATH,
    source_review_path: SOURCE_REVIEW_PATH,
    implementation_evidence_path: None,
    source_review_schema_version: SOURCE_REVIEW_SCHEMA_VERSION,
    source_review_claim_boundary: SOURCE_REVIEW_CLAIM_BOUNDARY,
    dependency_contract_files: &DEPENDENCY_CONTRACT_FILES,
    reference_start: REFERENCE_START,
    reference_end: REFERENCE_END,
    fixture_utc: FIXTURE_UTC,
    user_agent: USER_AGENT_V3,
    candidates: &CANDIDATES,
    requests: &REQUESTS,
    expected_source_documents: &EXPECTED_SOURCE_DOCUMENTS,
};

const LINEAGE_V4: Lineage = Lineage {
    label: "version-4",
    registration_path: REGISTRATION_PATH_V4,
    registration_sha256: REGISTRATION_SHA256_V4,
    registration_schema_version: REGISTRATION_SCHEMA_VERSION_V4,
    registration_id: REGISTRATION_ID_V4,
    protocol_version: PROTOCOL_VERSION_V4,
    observation_schema_version: OBSERVATION_SCHEMA_VERSION_V4,
    live_execution_mode: LIVE_EXECUTION_MODE_V4,
    fixture_execution_mode: FIXTURE_EXECUTION_MODE_V4,
    live_output_path: LIVE_OUTPUT_PATH_V4,
    fixture_output_path: FIXTURE_OUTPUT_PATH_V4,
    source_review_path: SOURCE_REVIEW_PATH_V4,
    implementation_evidence_path: Some(IMPLEMENTATION_EVIDENCE_PATH_V4),
    source_review_schema_version: SOURCE_REVIEW_SCHEMA_VERSION,
    source_review_claim_boundary: SOURCE_REVIEW_CLAIM_BOUNDARY,
    dependency_contract_files: &DEPENDENCY_CONTRACT_FILES_V4,
    reference_start: REFERENCE_START,
    reference_end: REFERENCE_END,
    fixture_utc: FIXTURE_UTC,
    user_agent: USER_AGENT_V4,
    candidates: &CANDIDATES,
    requests: &REQUESTS_V4,
    expected_source_documents: &EXPECTED_SOURCE_DOCUMENTS_V4,
};

fn lineage_for_registration(root: &Path, path: &Path) -> Result<&'static Lineage, TaskError> {
    if path == root.join(LINEAGE_V3.registration_path) {
        Ok(&LINEAGE_V3)
    } else if path == root.join(LINEAGE_V4.registration_path) {
        Ok(&LINEAGE_V4)
    } else {
        Err(TaskError::Audit(
            "successor executor accepts only the immutable version-3 or version-4 registration"
                .to_owned(),
        ))
    }
}

pub(super) fn accepts_registration(root: &Path, path: &Path) -> bool {
    path == root.join(LINEAGE_V3.registration_path)
        || path == root.join(LINEAGE_V4.registration_path)
}

#[derive(Debug)]
struct Registration {
    sha256: String,
    registered_at: OffsetDateTime,
    expires_at: OffsetDateTime,
    reference_start: OffsetDateTime,
    reference_end: OffsetDateTime,
}

#[derive(Debug)]
struct SourceReviewEvidence {
    path: String,
    sha256: String,
    retrieved_at_utc: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SourceReviewDocument {
    schema_version: String,
    registration_id: String,
    registration_sha256: String,
    retrieved_at_utc: String,
    network_access: bool,
    documents: Vec<SourceReviewEntry>,
    material_change_detected: bool,
    review_verdict: String,
    claim_boundary: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SourceReviewEntry {
    url: String,
    final_url: String,
    redirect_count: u64,
    http_status: u16,
    bytes: u64,
    media_type: String,
    sha256: String,
    registered_sha256: String,
    changed_from_registration: bool,
    material_change_detected: bool,
    review: String,
}

#[derive(Debug)]
struct ImplementationEvidence {
    path: String,
    sha256: String,
    implementation_commit: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ImplementationEvidenceDocument {
    schema_version: String,
    registration_id: String,
    registration_sha256: String,
    implementation_commit: String,
    recorded_at_utc: String,
    evidence_classes: Vec<String>,
    network_access: bool,
    provider_access: bool,
    waveform_access: bool,
    dependencies_introduced: bool,
    implementation_source: ImplementationFileEvidence,
    fixtures: Vec<ImplementationFileEvidence>,
    fixture_result: ImplementationFileEvidence,
    quality_gates: Vec<ImplementationGateEvidence>,
    qualification: Qualification,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ImplementationFileEvidence {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ImplementationGateEvidence {
    command: String,
    outcome: String,
    details: String,
}

pub(super) fn run_live(root: &Path, arguments: Arguments) -> Result<(), TaskError> {
    let lineage = lineage_for_registration(root, &arguments.registration)?;
    let registration = load_registration(root, &arguments.registration, lineage)?;
    validate_output(root, &arguments.output, lineage.live_output_path, lineage)?;
    let now = OffsetDateTime::now_utc();
    if now < registration.registered_at || now > registration.expires_at {
        return Err(TaskError::Audit(format!(
            "{} inventory-comparison authorization is outside its UTC validity window; no resolver, DNS lookup, socket, or output write was attempted",
            lineage.label
        )));
    }
    let git = read_git_state(root)?;
    if !git.worktree_clean_before_output {
        return Err(TaskError::Audit(format!(
            "{} live comparison requires a clean committed worktree before resolver construction",
            lineage.label
        )));
    }
    let implementation_evidence = load_implementation_evidence(root, lineage)?;
    let source_review = load_source_review(root, now, lineage)?;
    validate_dependency_contract(root, lineage)?;
    let clock: Arc<dyn LiveClock> = Arc::new(SystemLiveClock::new());
    let transport = https::HttpsTransport::production(Arc::clone(&clock))?;
    let mut transport = LiveTransport { inner: transport };
    let observation = execute(
        ExecutionContext {
            lineage,
            registration: &registration,
            source_review: Some(&source_review),
            implementation_evidence: implementation_evidence.as_ref(),
            git: &git,
            execution_mode: lineage.live_execution_mode,
        },
        clock.as_ref(),
        &mut transport,
    )?;
    let passed = observation.executor_verdict == "pass";
    write_observation(&arguments.output, &observation, lineage)?;
    if passed {
        Ok(())
    } else {
        Err(TaskError::Audit(format!(
            "{} live inventory comparison failed; append-only evidence was written and no request was retried",
            lineage.label
        )))
    }
}

pub(super) fn run_fixture(root: &Path, arguments: Arguments) -> Result<(), TaskError> {
    let lineage = lineage_for_registration(root, &arguments.registration)?;
    let registration = load_registration(root, &arguments.registration, lineage)?;
    validate_output(
        root,
        &arguments.output,
        lineage.fixture_output_path,
        lineage,
    )?;
    let git = read_git_state(root)?;
    let clock = ManualClock::new(
        OffsetDateTime::parse(lineage.fixture_utc, &Rfc3339)
            .map_err(|source| TaskError::Audit(format!("parse fixture UTC: {source}")))?,
    );
    let mut transport = FixtureTransport::load(root, lineage)?;
    let observation = execute(
        ExecutionContext {
            lineage,
            registration: &registration,
            source_review: None,
            implementation_evidence: None,
            git: &git,
            execution_mode: lineage.fixture_execution_mode,
        },
        &clock,
        &mut transport,
    )?;
    if observation.executor_verdict != "pass" {
        return Err(TaskError::Audit(format!(
            "{} synthetic fixture unexpectedly failed",
            lineage.label
        )));
    }
    write_observation(&arguments.output, &observation, lineage)
}

fn load_registration(
    root: &Path,
    path: &Path,
    lineage: &Lineage,
) -> Result<Registration, TaskError> {
    if path != root.join(lineage.registration_path) {
        return Err(TaskError::Audit(format!(
            "{} executor accepts only `{}`",
            lineage.label, lineage.registration_path
        )));
    }
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| TaskError::Io("inspect successor registration", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "{} registration must be a regular non-symlink file",
            lineage.label
        )));
    }
    if metadata.len() > MAXIMUM_REGISTRATION_BYTES {
        return Err(TaskError::Audit(format!(
            "{} registration exceeds {MAXIMUM_REGISTRATION_BYTES} bytes",
            lineage.label
        )));
    }
    let bytes = read_bounded_file(path, MAXIMUM_REGISTRATION_BYTES)
        .map_err(|source| TaskError::Io("read successor registration", source))?;
    let actual_sha256 = sha256_hex(&bytes);
    if actual_sha256 != lineage.registration_sha256 {
        return Err(TaskError::Audit(format!(
            "{} registration SHA-256 mismatch: expected {}, found {actual_sha256}",
            lineage.label, lineage.registration_sha256
        )));
    }
    let document: Value = serde_json::from_slice(&bytes)
        .map_err(|source| TaskError::Audit(format!("parse successor registration: {source}")))?;
    validate_registration_document(&document, lineage)?;
    Ok(Registration {
        sha256: actual_sha256,
        registered_at: parse_utc_pointer(&document, "/registered_at_utc")?,
        expires_at: parse_utc_pointer(&document, "/expires_at_utc")?,
        reference_start: parse_utc_pointer(&document, "/reference_interval_utc/start")?,
        reference_end: parse_utc_pointer(&document, "/reference_interval_utc/end")?,
    })
}

fn validate_dependency_contract(root: &Path, lineage: &Lineage) -> Result<(), TaskError> {
    validate_dependency_contract_files(root, lineage.dependency_contract_files, lineage)
}

fn validate_dependency_contract_files(
    root: &Path,
    files: &[DependencyContractFile<'_>],
    lineage: &Lineage,
) -> Result<(), TaskError> {
    for file in files {
        let full_path = root.join(file.path);
        let metadata = fs::symlink_metadata(&full_path)
            .map_err(|source| TaskError::Io("inspect successor dependency contract", source))?;
        if !metadata.is_file()
            || metadata.file_type().is_symlink()
            || metadata.len() > MAXIMUM_DEPENDENCY_CONTRACT_BYTES
        {
            return Err(TaskError::Audit(format!(
                "{} dependency contract file `{}` is not a bounded regular file",
                lineage.label, file.path
            )));
        }
        let bytes = read_bounded_file(&full_path, MAXIMUM_DEPENDENCY_CONTRACT_BYTES)
            .map_err(|source| TaskError::Io("read successor dependency contract", source))?;
        let actual_sha256 = sha256_hex(&bytes);
        if actual_sha256 != file.expected_sha256 {
            return Err(TaskError::Audit(format!(
                "{} dependency contract file `{}` differs from its registered baseline",
                lineage.label, file.path
            )));
        }
    }
    Ok(())
}

fn validate_registration_document(document: &Value, lineage: &Lineage) -> Result<(), TaskError> {
    require_json_string(
        document,
        "/schema_version",
        lineage.registration_schema_version,
    )?;
    require_json_string(document, "/registration_id", lineage.registration_id)?;
    require_json_string(document, "/protocol_version", lineage.protocol_version)?;
    require_json_bool(document, "/execution_authorized", true)?;
    require_json_u64(document, "/maximum_executions", 1)?;
    require_json_string(
        document,
        "/executor/live_output_path",
        lineage.live_output_path,
    )?;
    require_json_string(
        document,
        "/executor/fixture_output_path",
        lineage.fixture_output_path,
    )?;
    require_json_string(
        document,
        "/executor/required_result_schema_version",
        lineage.observation_schema_version,
    )?;
    require_json_bool(
        document,
        "/executor/live_execution_permitted_during_implementation",
        false,
    )?;
    require_json_u64(document, "/limits/requests", 8)?;
    require_json_u64(document, "/limits/requests_per_candidate", 4)?;
    require_json_u64(
        document,
        "/limits/maximum_response_bytes_per_request",
        u64::try_from(MAXIMUM_RESPONSE_BYTES_PER_REQUEST).unwrap_or(u64::MAX),
    )?;
    require_json_u64(
        document,
        "/limits/maximum_response_bytes_per_candidate",
        MAXIMUM_RESPONSE_BYTES_PER_CANDIDATE,
    )?;
    require_json_u64(
        document,
        "/limits/maximum_total_response_bytes",
        MAXIMUM_TOTAL_RESPONSE_BYTES,
    )?;
    require_json_string(
        document,
        "/official_source_review/required_path",
        lineage.source_review_path,
    )?;
    let order = document
        .pointer("/request_order")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            TaskError::Audit(format!("{} request_order must be an array", lineage.label))
        })?;
    if order.len() != lineage.requests.len() {
        return Err(TaskError::Audit(format!(
            "{} request_order length differs from the compiled contract",
            lineage.label
        )));
    }
    for (value, expected) in order.iter().zip(lineage.requests.iter()) {
        if value.as_str() != Some(expected.request_id) {
            return Err(TaskError::Audit(format!(
                "{} request_order differs from the compiled contract",
                lineage.label
            )));
        }
    }
    let registered_candidates = document
        .pointer("/candidates")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            TaskError::Audit(format!("{} candidates must be an array", lineage.label))
        })?;
    if registered_candidates.len() != lineage.candidates.len() {
        return Err(TaskError::Audit(format!(
            "{} candidate count differs from the compiled contract",
            lineage.label
        )));
    }
    for (candidate, expected_candidate) in
        registered_candidates.iter().zip(lineage.candidates.iter())
    {
        if candidate.pointer("/candidate_id").and_then(Value::as_str)
            != Some(expected_candidate.candidate_id)
            || candidate.pointer("/provider").and_then(Value::as_str)
                != Some(expected_candidate.provider)
            || candidate.pointer("/network").and_then(Value::as_str)
                != Some(expected_candidate.network)
        {
            return Err(TaskError::Audit(format!(
                "{} candidate identity differs from the compiled contract",
                lineage.label
            )));
        }
        let registered_requests = candidate
            .pointer("/requests")
            .and_then(Value::as_array)
            .ok_or_else(|| TaskError::Audit("candidate requests must be an array".to_owned()))?;
        let expected_requests =
            &lineage.requests[expected_candidate.request_start..expected_candidate.request_end];
        if registered_requests.len() != expected_requests.len() {
            return Err(TaskError::Audit(
                "candidate request count differs from the compiled contract".to_owned(),
            ));
        }
        for (request, expected) in registered_requests.iter().zip(expected_requests.iter()) {
            if request.pointer("/request_id").and_then(Value::as_str) != Some(expected.request_id)
                || request.pointer("/url").and_then(Value::as_str) != Some(expected.expected.url)
                || request
                    .pointer("/canonical_request_sha256")
                    .and_then(Value::as_str)
                    != Some(expected.expected.request_sha256)
                || request.pointer("/channel_family").and_then(Value::as_str)
                    != Some(expected.channel_family)
            {
                return Err(TaskError::Audit(format!(
                    "{} request differs from the compiled contract",
                    lineage.label
                )));
            }
        }
    }
    let start = parse_utc_pointer(document, "/reference_interval_utc/start")?;
    let end = parse_utc_pointer(document, "/reference_interval_utc/end")?;
    if start >= end
        || format_utc(start).map_err(TaskError::from)? != lineage.reference_start
        || format_utc(end).map_err(TaskError::from)? != lineage.reference_end
    {
        return Err(TaskError::Audit(format!(
            "{} reference interval differs from the compiled contract",
            lineage.label
        )));
    }
    Ok(())
}

fn parse_utc_pointer(document: &Value, pointer: &str) -> Result<OffsetDateTime, TaskError> {
    let value = document
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| TaskError::Audit(format!("missing UTC field `{pointer}`")))?;
    OffsetDateTime::parse(value, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse UTC field `{pointer}`: {source}")))
}

fn validate_output(
    root: &Path,
    output: &Path,
    expected: &str,
    lineage: &Lineage,
) -> Result<(), TaskError> {
    if output != root.join(expected) {
        return Err(TaskError::Audit(format!(
            "{} output must be the fixed create-new path `{expected}`",
            lineage.label
        )));
    }
    validate_new_output(root, output)
}

fn load_source_review(
    root: &Path,
    now: OffsetDateTime,
    lineage: &Lineage,
) -> Result<SourceReviewEvidence, TaskError> {
    let path = root.join(lineage.source_review_path);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|source| TaskError::Io("inspect successor source review", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "{} source review must be a regular non-symlink file",
            lineage.label
        )));
    }
    if metadata.len() > MAXIMUM_SOURCE_REVIEW_BYTES {
        return Err(TaskError::Audit(format!(
            "{} source review exceeds its byte bound",
            lineage.label
        )));
    }
    let bytes = read_bounded_file(&path, MAXIMUM_SOURCE_REVIEW_BYTES)
        .map_err(|source| TaskError::Io("read successor source review", source))?;
    let document: SourceReviewDocument = serde_json::from_slice(&bytes)
        .map_err(|source| TaskError::Audit(format!("parse successor source review: {source}")))?;
    validate_source_review_document(&document, lineage)?;
    let retrieved = OffsetDateTime::parse(&document.retrieved_at_utc, &Rfc3339)
        .map_err(|source| TaskError::Audit(format!("parse source-review UTC: {source}")))?;
    let age = now - retrieved;
    if age.is_negative() || age.whole_hours() >= 24 {
        return Err(TaskError::Audit(format!(
            "{} source review must be no more than 24 hours old",
            lineage.label
        )));
    }
    Ok(SourceReviewEvidence {
        path: lineage.source_review_path.to_owned(),
        sha256: sha256_hex(&bytes),
        retrieved_at_utc: document.retrieved_at_utc,
    })
}

fn validate_source_review_document(
    document: &SourceReviewDocument,
    lineage: &Lineage,
) -> Result<(), TaskError> {
    if document.schema_version != lineage.source_review_schema_version
        || document.registration_id != lineage.registration_id
        || document.registration_sha256 != lineage.registration_sha256
        || !document.network_access
        || document.material_change_detected
        || document.review_verdict != "pass_for_registered_metadata_execution"
        || document.claim_boundary != lineage.source_review_claim_boundary
        || document.documents.len() != lineage.expected_source_documents.len()
    {
        return Err(TaskError::Audit(format!(
            "{} source review does not satisfy its strict top-level contract",
            lineage.label
        )));
    }
    for (entry, expected) in document
        .documents
        .iter()
        .zip(lineage.expected_source_documents.iter())
    {
        if entry.url != expected.url
            || entry.final_url != expected.url
            || entry.redirect_count != 0
            || entry.http_status != 200
            || entry.bytes == 0
            || entry.media_type.is_empty()
            || entry.registered_sha256 != expected.registered_sha256
            || entry.changed_from_registration != (entry.sha256 != entry.registered_sha256)
            || entry.material_change_detected
            || entry.review.trim().is_empty()
        {
            return Err(TaskError::Audit(format!(
                "{} source-review entry differs from the frozen source contract",
                lineage.label
            )));
        }
        validate_sha256(&entry.sha256, "source-review sha256")?;
        validate_sha256(&entry.registered_sha256, "source-review registered sha256")?;
    }
    Ok(())
}

fn load_implementation_evidence(
    root: &Path,
    lineage: &Lineage,
) -> Result<Option<ImplementationEvidence>, TaskError> {
    let Some(expected_path) = lineage.implementation_evidence_path else {
        return Ok(None);
    };
    let path = root.join(expected_path);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|source| TaskError::Io("inspect successor implementation evidence", source))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(TaskError::Audit(format!(
            "{} implementation evidence must be a regular non-symlink file",
            lineage.label
        )));
    }
    if metadata.len() > MAXIMUM_IMPLEMENTATION_EVIDENCE_BYTES {
        return Err(TaskError::Audit(format!(
            "{} implementation evidence exceeds its byte bound",
            lineage.label
        )));
    }
    let bytes = read_bounded_file(&path, MAXIMUM_IMPLEMENTATION_EVIDENCE_BYTES)
        .map_err(|source| TaskError::Io("read successor implementation evidence", source))?;
    let document: ImplementationEvidenceDocument =
        serde_json::from_slice(&bytes).map_err(|source| {
            TaskError::Audit(format!("parse successor implementation evidence: {source}"))
        })?;
    validate_implementation_evidence_document(root, &document, lineage)?;
    Ok(Some(ImplementationEvidence {
        path: expected_path.to_owned(),
        sha256: sha256_hex(&bytes),
        implementation_commit: document.implementation_commit,
    }))
}

fn validate_implementation_evidence_document(
    root: &Path,
    document: &ImplementationEvidenceDocument,
    lineage: &Lineage,
) -> Result<(), TaskError> {
    if document.schema_version != "eew.fdsn-successor-v4-implementation/1"
        || document.registration_id != lineage.registration_id
        || document.registration_sha256 != lineage.registration_sha256
        || document.network_access
        || document.provider_access
        || document.waveform_access
        || document.dependencies_introduced
        || document.qualification != Qualification::all_false()
        || document.evidence_classes
            != [
                "official_standard_derived_synthetic_fixture",
                "synthetic_fault_injection",
                "component_only",
            ]
    {
        return Err(TaskError::Audit(format!(
            "{} implementation evidence violates its strict claim boundary",
            lineage.label
        )));
    }
    validate_commit_identifier(&document.implementation_commit).map_err(TaskError::Audit)?;
    let recorded =
        OffsetDateTime::parse(&document.recorded_at_utc, &Rfc3339).map_err(|source| {
            TaskError::Audit(format!("parse implementation evidence UTC: {source}"))
        })?;
    if format_utc(recorded).map_err(TaskError::from)? != document.recorded_at_utc {
        return Err(TaskError::Audit(
            "implementation evidence UTC is not canonical".to_owned(),
        ));
    }

    validate_implementation_file(root, &document.implementation_source, SUCCESSOR_SOURCE_PATH)?;
    if document.fixtures.len() != lineage.requests.len() {
        return Err(TaskError::Audit(
            "implementation evidence fixture count differs from the registered lineage".to_owned(),
        ));
    }
    for (file, request) in document.fixtures.iter().zip(lineage.requests.iter()) {
        validate_implementation_file(root, file, request.fixture_path)?;
    }
    validate_implementation_file(root, &document.fixture_result, lineage.fixture_output_path)?;

    for required_command in [
        "cargo test -p xtask provider_audit::inventory_compare::live::successor::tests",
        "cargo xtask provider-audit compare-inventory-fixture --registration internal/audits/2026-08-13-two-region-inventory-comparison-registration-v4.json --output internal/evidence/reports/2026-08-13-two-region-inventory-comparison-split-fixture-v4.json",
        "cargo xtask ci",
    ] {
        if !document.quality_gates.iter().any(|gate| {
            gate.command == required_command && gate.outcome == "pass" && !gate.details.is_empty()
        }) {
            return Err(TaskError::Audit(format!(
                "implementation evidence lacks passing gate `{required_command}`"
            )));
        }
    }
    if document.quality_gates.iter().any(|gate| {
        gate.command.is_empty()
            || gate.details.is_empty()
            || !matches!(gate.outcome.as_str(), "pass" | "not_run")
    }) {
        return Err(TaskError::Audit(
            "implementation evidence contains an invalid gate record".to_owned(),
        ));
    }
    Ok(())
}

fn validate_implementation_file(
    root: &Path,
    evidence: &ImplementationFileEvidence,
    expected_path: &str,
) -> Result<(), TaskError> {
    if evidence.path != expected_path {
        return Err(TaskError::Audit(format!(
            "implementation file path differs from `{expected_path}`"
        )));
    }
    validate_sha256(&evidence.sha256, "implementation file sha256")?;
    let path = root.join(expected_path);
    let metadata = fs::symlink_metadata(&path)
        .map_err(|source| TaskError::Io("inspect implementation evidence file", source))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() != evidence.bytes
        || metadata.len() > MAXIMUM_DEPENDENCY_CONTRACT_BYTES
    {
        return Err(TaskError::Audit(format!(
            "implementation file `{expected_path}` is missing, unbounded, linked, or has the wrong length"
        )));
    }
    let bytes = read_bounded_file(&path, MAXIMUM_DEPENDENCY_CONTRACT_BYTES)
        .map_err(|source| TaskError::Io("read implementation evidence file", source))?;
    if sha256_hex(&bytes) != evidence.sha256 {
        return Err(TaskError::Audit(format!(
            "implementation file `{expected_path}` differs from its evidence hash"
        )));
    }
    Ok(())
}

#[derive(Debug)]
struct ManualClock {
    utc: OffsetDateTime,
    next_monotonic_ns: AtomicU64,
}

impl ManualClock {
    fn new(utc: OffsetDateTime) -> Self {
        Self {
            utc,
            next_monotonic_ns: AtomicU64::new(0),
        }
    }
}

impl LiveClock for ManualClock {
    fn monotonic_ns(&self) -> u64 {
        self.next_monotonic_ns.fetch_add(1_000, Ordering::SeqCst)
    }

    fn utc_now(&self) -> OffsetDateTime {
        self.utc
    }
}

#[derive(Debug)]
struct SuccessorAttempt {
    transport: Option<https::TransportEvidence>,
    result: Result<ParsedResponse, AttemptFailure>,
}

#[derive(Debug, Clone)]
struct AttemptFailure {
    stage: &'static str,
    category: &'static str,
    detail: String,
}

trait SuccessorTransport {
    fn get(&mut self, request: &LiveRequest<'_>) -> SuccessorAttempt;
}

struct LiveTransport<R, C> {
    inner: https::HttpsTransport<R, C>,
}

impl<R, C> SuccessorTransport for LiveTransport<R, C>
where
    R: https::Resolver,
    C: https::Connector,
{
    fn get(&mut self, request: &LiveRequest<'_>) -> SuccessorAttempt {
        let attempt = self.inner.execute(request);
        SuccessorAttempt {
            transport: Some(attempt.evidence),
            result: attempt.result.map_err(|failure| AttemptFailure {
                stage: failure.stage,
                category: failure.category,
                detail: failure.detail,
            }),
        }
    }
}

#[derive(Debug)]
struct FixtureTransport {
    responses: VecDeque<ParsedResponse>,
}

impl FixtureTransport {
    fn load(root: &Path, lineage: &Lineage) -> Result<Self, TaskError> {
        let mut responses = VecDeque::with_capacity(lineage.requests.len());
        for request in lineage.requests {
            let body = read_bounded_file(
                &root.join(request.fixture_path),
                u64::try_from(MAXIMUM_RESPONSE_BYTES_PER_REQUEST).unwrap_or(u64::MAX),
            )
            .map_err(|source| TaskError::Io("read successor inventory fixture", source))?;
            let bytes = http_response("200 OK", &["Content-Type: text/plain"], &body);
            let response = parse_response_bytes(
                &bytes,
                ResponseLimits {
                    maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                    maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                    maximum_body_bytes: MAXIMUM_RESPONSE_BYTES_PER_REQUEST,
                },
            )
            .map_err(|source| TaskError::Audit(format!("parse fixture HTTP response: {source}")))?;
            responses.push_back(response);
        }
        Ok(Self { responses })
    }
}

impl SuccessorTransport for FixtureTransport {
    fn get(&mut self, _request: &LiveRequest<'_>) -> SuccessorAttempt {
        let result = self.responses.pop_front().ok_or_else(|| AttemptFailure {
            stage: "fixture",
            category: "missing_fixture_response",
            detail: "fixture transport has no response for the registered request".to_owned(),
        });
        SuccessorAttempt {
            transport: None,
            result,
        }
    }
}

fn http_response(status: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
    let mut response = format!("HTTP/1.1 {status}\r\n").into_bytes();
    for header in headers {
        response.extend_from_slice(header.as_bytes());
        response.extend_from_slice(b"\r\n");
    }
    response.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    response.extend_from_slice(body);
    response
}

#[derive(Debug, Clone)]
struct RequestTiming {
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
}

#[derive(Debug)]
struct ProcessedRequest {
    observation: RequestObservation,
    accepted_rows: Vec<InventoryRow>,
    failure_scope: Option<&'static str>,
}

#[derive(Debug, Clone, Copy)]
struct ExecutionContext<'a> {
    lineage: &'a Lineage,
    registration: &'a Registration,
    source_review: Option<&'a SourceReviewEvidence>,
    implementation_evidence: Option<&'a ImplementationEvidence>,
    git: &'a GitState,
    execution_mode: &'a str,
}

fn execute(
    context: ExecutionContext<'_>,
    clock: &dyn LiveClock,
    transport: &mut impl SuccessorTransport,
) -> Result<Observation, TaskError> {
    let lineage = context.lineage;
    let total_started = read_clock(clock)?;
    let mut execution_completed = total_started.clone();
    let total_deadline_ns = total_started
        .monotonic_ns
        .checked_add(TOTAL_DEADLINE_NS)
        .ok_or_else(|| TaskError::Audit("successor total deadline overflow".to_owned()))?;
    let mut candidates = Vec::with_capacity(lineage.candidates.len());
    let mut failures = Vec::new();
    let mut total_response_bytes = 0_u64;
    let mut global_stop = false;

    for candidate in lineage.candidates.iter().copied() {
        if global_stop {
            break;
        }
        let candidate_started = read_clock(clock)?;
        let candidate_deadline_ns = candidate_started
            .monotonic_ns
            .checked_add(CANDIDATE_DEADLINE_NS)
            .ok_or_else(|| TaskError::Audit("successor candidate deadline overflow".to_owned()))?;
        let mut request_observations = Vec::with_capacity(4);
        let mut accepted_rows = Vec::new();
        let mut identities = BTreeSet::new();
        let mut candidate_response_bytes = 0_u64;
        let mut candidate_failure = None;
        let mut candidate_completed = candidate_started.clone();

        for request_spec in &lineage.requests[candidate.request_start..candidate.request_end] {
            let started = read_clock(clock)?;
            let request = LiveRequest {
                host: request_spec.expected.host,
                url: request_spec.expected.url,
                request_target: request_target(&request_spec.expected)?,
                user_agent: lineage.user_agent,
                accept: ACCEPT,
                accept_encoding: ACCEPT_ENCODING,
                maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                maximum_header_fields: MAXIMUM_HEADER_FIELDS,
                maximum_response_bytes: MAXIMUM_RESPONSE_BYTES_PER_REQUEST,
                connect_timeout_ns: CONNECT_TIMEOUT_NS,
                read_write_timeout_ns: READ_WRITE_TIMEOUT_NS,
                candidate_deadline_ns,
                total_deadline_ns,
            };
            let attempt = transport.get(&request);
            let completed = read_clock(clock)?;
            let timing = RequestTiming {
                started_at_utc: started.utc,
                completed_at_utc: completed.utc.clone(),
                started_monotonic_ns: started.monotonic_ns,
                completed_monotonic_ns: completed.monotonic_ns,
                duration_monotonic_ns: completed
                    .monotonic_ns
                    .checked_sub(started.monotonic_ns)
                    .ok_or_else(|| {
                        TaskError::Audit("successor request monotonic clock regressed".to_owned())
                    })?,
            };
            candidate_completed = completed.clone();
            execution_completed = completed;
            let mut processed = process_attempt(
                context,
                request_spec,
                timing,
                attempt,
                &mut candidate_response_bytes,
                &mut total_response_bytes,
            )?;
            apply_deadline_policy(
                &mut processed,
                request_spec,
                candidate_completed.monotonic_ns,
                candidate_deadline_ns,
                total_deadline_ns,
            );

            if processed.failure_scope.is_none() {
                let mut duplicate = false;
                for row in &processed.accepted_rows {
                    let identity = row_identity(row);
                    if !identities.insert(identity) {
                        duplicate = true;
                        break;
                    }
                }
                if duplicate {
                    for row in &processed.accepted_rows {
                        identities.remove(&row_identity(row));
                    }
                    let failure = failure(
                        candidate.candidate_id,
                        request_spec.request_id,
                        "aggregation",
                        "duplicate_identity_epoch_across_responses",
                        "candidate responses contain a duplicate identity and metadata epoch",
                        "candidate_local",
                    );
                    processed.observation.outcome = "failed".to_owned();
                    processed.observation.row_count = 0;
                    processed.observation.normalized_rows_sha256 = sha256_hex(b"[]");
                    processed.observation.failure = Some(failure.clone());
                    processed.accepted_rows.clear();
                    processed.failure_scope = Some("candidate_local");
                }
            }

            if processed.failure_scope.is_none() {
                let new_count = accepted_rows
                    .len()
                    .checked_add(processed.accepted_rows.len())
                    .ok_or_else(|| TaskError::Audit("candidate row count overflow".to_owned()))?;
                if new_count > MAXIMUM_ROWS_PER_CANDIDATE {
                    let failure = failure(
                        candidate.candidate_id,
                        request_spec.request_id,
                        "aggregation",
                        "candidate_row_limit_exceeded",
                        "candidate rows exceed the frozen aggregate row limit",
                        "candidate_local",
                    );
                    processed.observation.outcome = "failed".to_owned();
                    processed.observation.row_count = 0;
                    processed.observation.normalized_rows_sha256 = sha256_hex(b"[]");
                    processed.observation.failure = Some(failure.clone());
                    processed.accepted_rows.clear();
                    processed.failure_scope = Some("candidate_local");
                }
            }

            accepted_rows.extend(processed.accepted_rows);
            if let Some(request_failure) = processed.observation.failure.clone() {
                failures.push(request_failure.clone());
                candidate_failure = Some(request_failure);
            }
            let scope = processed.failure_scope;
            request_observations.push(processed.observation);
            if let Some(scope) = scope {
                global_stop = scope == "global";
                break;
            }
        }

        accepted_rows.sort();
        let complete = candidate_failure.is_none()
            && request_observations.len() == candidate.request_end - candidate.request_start;
        candidates.push(build_candidate(
            candidate,
            &candidate_started.utc,
            &candidate_completed.utc,
            candidate_started.monotonic_ns,
            candidate_completed.monotonic_ns,
            candidate_response_bytes,
            request_observations,
            accepted_rows,
            candidate_failure,
            complete,
        )?);
    }

    let total_duration = execution_completed
        .monotonic_ns
        .checked_sub(total_started.monotonic_ns)
        .ok_or_else(|| TaskError::Audit("successor total monotonic clock regressed".to_owned()))?;
    let requests_attempted = candidates
        .iter()
        .try_fold(0_usize, |total, candidate| {
            total.checked_add(candidate.requests.len())
        })
        .ok_or_else(|| TaskError::Audit("request count overflow".to_owned()))?;
    let passed = failures.is_empty()
        && candidates.len() == lineage.candidates.len()
        && requests_attempted == lineage.requests.len()
        && candidates.iter().all(|candidate| candidate.complete);
    let observation = Observation {
        schema_version: lineage.observation_schema_version.to_owned(),
        protocol_version: lineage.protocol_version.to_owned(),
        registration_id: lineage.registration_id.to_owned(),
        registration_sha256: context.registration.sha256.clone(),
        source_review: context
            .source_review
            .map(|review| SourceReviewEvidenceRecord {
                path: review.path.clone(),
                sha256: review.sha256.clone(),
                retrieved_at_utc: review.retrieved_at_utc.clone(),
            }),
        implementation_evidence: context.implementation_evidence.map(|evidence| {
            ImplementationEvidenceRecord {
                path: evidence.path.clone(),
                sha256: evidence.sha256.clone(),
                implementation_commit: evidence.implementation_commit.clone(),
            }
        }),
        implementation_commit: context.git.implementation_commit.clone(),
        worktree_clean_before_output: context.git.worktree_clean_before_output,
        execution_mode: context.execution_mode.to_owned(),
        evidence_class: EVIDENCE_CLASS.to_owned(),
        network_access: context.execution_mode == lineage.live_execution_mode
            && candidates.iter().any(|candidate| {
                candidate.requests.iter().any(|request| {
                    request
                        .transport
                        .as_ref()
                        .is_some_and(https::TransportEvidence::network_attempted)
                })
            }),
        provider_bytes_received: context.execution_mode == lineage.live_execution_mode
            && candidates.iter().any(|candidate| {
                candidate.requests.iter().any(|request| {
                    request
                        .transport
                        .as_ref()
                        .is_some_and(https::TransportEvidence::provider_bytes_received)
                })
            }),
        execution_host: ExecutionHost {
            operating_system: env::consts::OS.to_owned(),
            architecture: env::consts::ARCH.to_owned(),
        },
        started_at_utc: total_started.utc,
        completed_at_utc: execution_completed.utc,
        started_monotonic_ns: total_started.monotonic_ns,
        completed_monotonic_ns: execution_completed.monotonic_ns,
        duration_monotonic_ns: total_duration,
        registered_request_order: lineage
            .requests
            .iter()
            .map(|request| request.request_id.to_owned())
            .collect(),
        requests_attempted,
        total_response_bytes,
        candidates,
        failure_count: failures.len(),
        failures,
        executor_verdict: if passed { "pass" } else { "fail" }.to_owned(),
        comparison_verdict: COMPARISON_VERDICT.to_owned(),
        retention: Retention::frozen(),
        qualification: Qualification::all_false(),
    };
    validate_observation(&observation, lineage).map_err(TaskError::from)?;
    Ok(observation)
}

fn apply_deadline_policy(
    processed: &mut ProcessedRequest,
    request_spec: &RequestSpec,
    completed_monotonic_ns: u64,
    candidate_deadline_ns: u64,
    total_deadline_ns: u64,
) {
    if processed.failure_scope == Some("global") {
        return;
    }
    let deadline = if completed_monotonic_ns >= total_deadline_ns {
        Some((
            "total_deadline_exceeded",
            "request completion reached the frozen total monotonic deadline",
            "global",
        ))
    } else if completed_monotonic_ns >= candidate_deadline_ns {
        Some((
            "candidate_deadline_exceeded",
            "request completion reached the frozen candidate monotonic deadline",
            "candidate_local",
        ))
    } else {
        None
    };
    let Some((category, detail, scope)) = deadline else {
        return;
    };
    let deadline_failure = failure(
        request_spec.expected.candidate_id,
        request_spec.request_id,
        "deadline",
        category,
        detail,
        scope,
    );
    processed.observation.outcome = "failed".to_owned();
    processed.observation.row_count = 0;
    processed.observation.normalized_rows_sha256 = sha256_hex(b"[]");
    processed.observation.failure = Some(deadline_failure);
    processed.accepted_rows.clear();
    processed.failure_scope = Some(scope);
}

fn process_attempt(
    context: ExecutionContext<'_>,
    request_spec: &RequestSpec,
    timing: RequestTiming,
    attempt: SuccessorAttempt,
    candidate_response_bytes: &mut u64,
    total_response_bytes: &mut u64,
) -> Result<ProcessedRequest, TaskError> {
    match attempt.result {
        Err(attempt_failure) => {
            let scope = if attempt_failure.category == "total_deadline_exceeded" {
                "global"
            } else {
                "candidate_local"
            };
            let failure = failure(
                request_spec.expected.candidate_id,
                request_spec.request_id,
                attempt_failure.stage,
                attempt_failure.category,
                &attempt_failure.detail,
                scope,
            );
            Ok(ProcessedRequest {
                observation: failed_request(
                    request_spec,
                    timing,
                    attempt.transport,
                    None,
                    None,
                    failure,
                ),
                accepted_rows: Vec::new(),
                failure_scope: Some(scope),
            })
        }
        Ok(response) => process_response(
            context,
            request_spec,
            timing,
            attempt.transport,
            response,
            candidate_response_bytes,
            total_response_bytes,
        ),
    }
}

fn process_response(
    context: ExecutionContext<'_>,
    request_spec: &RequestSpec,
    timing: RequestTiming,
    transport: Option<https::TransportEvidence>,
    response: ParsedResponse,
    candidate_response_bytes: &mut u64,
    total_response_bytes: &mut u64,
) -> Result<ProcessedRequest, TaskError> {
    let lineage = context.lineage;
    let response_bytes = u64::try_from(response.body.len())
        .map_err(|_| TaskError::Audit("response size does not fit result schema".to_owned()))?;
    *candidate_response_bytes = candidate_response_bytes
        .checked_add(response_bytes)
        .ok_or_else(|| TaskError::Audit("candidate response byte count overflow".to_owned()))?;
    *total_response_bytes = total_response_bytes
        .checked_add(response_bytes)
        .ok_or_else(|| TaskError::Audit("total response byte count overflow".to_owned()))?;
    let http = HttpEvidence {
        version: response.http_version.to_owned(),
        status: response.status,
        framing: response.framing.name().to_owned(),
        header_bytes: response.header_bytes,
        header_fields: response.header_fields,
        media_type: response.media_type.clone(),
        content_encoding: response.content_encoding.clone(),
        location_header_present: response.location_header_present,
        authentication_challenge_present: response.authentication_challenge_present,
        set_cookie_present: response.set_cookie_present,
        upgrade_present: response.upgrade_present,
        declared_content_length: response.declared_content_length,
        response_bytes,
        response_sha256: sha256_hex(&response.body),
    };
    let diagnostic = error_diagnostic(&response);

    if context.execution_mode == lineage.live_execution_mode {
        let Some(evidence) = transport.as_ref() else {
            return Err(TaskError::Audit(format!(
                "live {} attempt is missing transport evidence",
                lineage.label
            )));
        };
        if let Err(error) = https::validate_evidence(
            evidence,
            https::EvidenceContract {
                expected_host: request_spec.expected.host,
                expected_url: request_spec.expected.url,
                maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                maximum_response_bytes: MAXIMUM_RESPONSE_BYTES_PER_REQUEST,
            },
        ) {
            let failure = failure(
                request_spec.expected.candidate_id,
                request_spec.request_id,
                "transport_validation",
                error.category(),
                &error.to_string(),
                "candidate_local",
            );
            return Ok(ProcessedRequest {
                observation: failed_request(
                    request_spec,
                    timing,
                    transport,
                    Some(http),
                    diagnostic,
                    failure,
                ),
                accepted_rows: Vec::new(),
                failure_scope: Some("candidate_local"),
            });
        }
    } else if transport.is_some() {
        return Err(TaskError::Audit(format!(
            "synthetic {} fixture unexpectedly contains network transport evidence",
            lineage.label
        )));
    }

    let policy_failure = classify_http_policy_failure(&response);
    if let Some((category, detail, scope)) = policy_failure {
        let failure = failure(
            request_spec.expected.candidate_id,
            request_spec.request_id,
            "http_policy",
            category,
            detail,
            scope,
        );
        return Ok(ProcessedRequest {
            observation: failed_request(
                request_spec,
                timing,
                transport,
                Some(http),
                diagnostic,
                failure,
            ),
            accepted_rows: Vec::new(),
            failure_scope: Some(scope),
        });
    }
    if *total_response_bytes > MAXIMUM_TOTAL_RESPONSE_BYTES {
        let failure = failure(
            request_spec.expected.candidate_id,
            request_spec.request_id,
            "bounds",
            "total_response_too_large",
            "responses exceed the frozen total byte bound",
            "global",
        );
        return Ok(ProcessedRequest {
            observation: failed_request(
                request_spec,
                timing,
                transport,
                Some(http),
                diagnostic,
                failure,
            ),
            accepted_rows: Vec::new(),
            failure_scope: Some("global"),
        });
    }
    if *candidate_response_bytes > MAXIMUM_RESPONSE_BYTES_PER_CANDIDATE {
        let failure = failure(
            request_spec.expected.candidate_id,
            request_spec.request_id,
            "bounds",
            "candidate_response_too_large",
            "candidate responses exceed the frozen aggregate byte bound",
            "candidate_local",
        );
        return Ok(ProcessedRequest {
            observation: failed_request(
                request_spec,
                timing,
                transport,
                Some(http),
                diagnostic,
                failure,
            ),
            accepted_rows: Vec::new(),
            failure_scope: Some("candidate_local"),
        });
    }

    let rows = match response.status {
        200 => {
            if !response
                .media_type
                .as_deref()
                .is_some_and(super::super::is_plain_text_media_type)
            {
                return Ok(local_response_failure(
                    request_spec,
                    timing,
                    transport,
                    http,
                    diagnostic,
                    "unexpected_media_type",
                    "HTTP 200 is not text/plain",
                ));
            }
            parse_channel_text(
                &response.body,
                ParseLimits {
                    expected_network: request_spec.expected.network,
                    channel_families: &[request_spec.channel_family],
                    reference_start: context.registration.reference_start,
                    reference_end: context.registration.reference_end,
                    maximum_response_bytes: MAXIMUM_RESPONSE_BYTES_PER_REQUEST,
                    maximum_line_bytes: MAXIMUM_LINE_BYTES,
                    maximum_rows: MAXIMUM_ROWS_PER_RESPONSE,
                },
            )
            .map_err(|error| {
                crate::provider_audit::inventory_compare::CompareError::new(
                    error.category(),
                    error.to_string(),
                )
            })
        }
        204 if response.body.is_empty() => Ok(Vec::new()),
        204 => Err(crate::provider_audit::inventory_compare::CompareError::new(
            "body_on_no_content",
            "HTTP 204 carried a body",
        )),
        status => Err(crate::provider_audit::inventory_compare::CompareError::new(
            "unexpected_http_status",
            format!("HTTP status {status} is not registered"),
        )),
    };
    match rows {
        Ok(rows) => {
            let row_hash = normalized_rows_sha256(&rows).map_err(TaskError::from)?;
            let outcome = if response.status == 204 {
                "no_content_204"
            } else if rows.is_empty() {
                "empty_inventory_200"
            } else {
                "inventory_rows"
            };
            Ok(ProcessedRequest {
                observation: RequestObservation {
                    request_id: request_spec.request_id.to_owned(),
                    candidate_id: request_spec.expected.candidate_id.to_owned(),
                    channel_family: request_spec.channel_family.to_owned(),
                    url: request_spec.expected.url.to_owned(),
                    canonical_request_sha256: request_spec.expected.request_sha256.to_owned(),
                    started_at_utc: timing.started_at_utc,
                    completed_at_utc: timing.completed_at_utc,
                    started_monotonic_ns: timing.started_monotonic_ns,
                    completed_monotonic_ns: timing.completed_monotonic_ns,
                    duration_monotonic_ns: timing.duration_monotonic_ns,
                    outcome: outcome.to_owned(),
                    transport,
                    http: Some(http),
                    error_diagnostic: None,
                    row_count: rows.len(),
                    normalized_rows_sha256: row_hash,
                    failure: None,
                },
                accepted_rows: rows,
                failure_scope: None,
            })
        }
        Err(error) => Ok(local_response_failure(
            request_spec,
            timing,
            transport,
            http,
            diagnostic,
            error.category(),
            &error.to_string(),
        )),
    }
}

fn classify_http_policy_failure(
    response: &ParsedResponse,
) -> Option<(&'static str, &'static str, &'static str)> {
    if response.location_header_present || (300..400).contains(&response.status) {
        return Some((
            "redirect",
            "redirect status or Location header is globally forbidden",
            "global",
        ));
    }
    if response.authentication_challenge_present {
        return Some((
            "authentication_challenge",
            "authentication challenge is globally forbidden",
            "global",
        ));
    }
    if matches!(response.status, 401 | 403 | 407 | 429) {
        return Some((
            "access_control_or_rate_limit",
            "HTTP access-control, proxy-authentication, or rate-limit status requires a global stop",
            "global",
        ));
    }
    if response.set_cookie_present {
        return Some(("cookie", "Set-Cookie is globally forbidden", "global"));
    }
    if response.upgrade_present {
        return Some((
            "protocol_upgrade",
            "HTTP protocol upgrade is globally forbidden",
            "global",
        ));
    }
    if response
        .content_encoding
        .as_deref()
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case(ACCEPT_ENCODING))
    {
        return Some((
            "unexpected_content_encoding",
            "non-identity content encoding requires a global stop",
            "global",
        ));
    }
    None
}

fn classify_http_evidence_policy_failure(http: &HttpEvidence) -> Option<&'static str> {
    if http.location_header_present || (300..400).contains(&http.status) {
        return Some("redirect");
    }
    if http.authentication_challenge_present {
        return Some("authentication_challenge");
    }
    if matches!(http.status, 401 | 403 | 407 | 429) {
        return Some("access_control_or_rate_limit");
    }
    if http.set_cookie_present {
        return Some("cookie");
    }
    if http.upgrade_present {
        return Some("protocol_upgrade");
    }
    if http
        .content_encoding
        .as_deref()
        .is_some_and(|encoding| !encoding.eq_ignore_ascii_case(ACCEPT_ENCODING))
    {
        return Some("unexpected_content_encoding");
    }
    None
}

fn error_diagnostic(response: &ParsedResponse) -> Option<FdsnErrorDiagnostic> {
    if matches!(response.status, 200 | 204)
        || !response
            .media_type
            .as_deref()
            .is_some_and(super::super::is_plain_text_media_type)
    {
        return None;
    }
    Some(normalize_fdsn_error(
        &response.body,
        response.status,
        MAXIMUM_ERROR_INPUT_BYTES,
        MAXIMUM_ERROR_REASON_BYTES,
    ))
}

fn local_response_failure(
    request_spec: &RequestSpec,
    timing: RequestTiming,
    transport: Option<https::TransportEvidence>,
    http: HttpEvidence,
    diagnostic: Option<FdsnErrorDiagnostic>,
    category: &str,
    detail: &str,
) -> ProcessedRequest {
    let failure = failure(
        request_spec.expected.candidate_id,
        request_spec.request_id,
        "validation",
        category,
        detail,
        "candidate_local",
    );
    ProcessedRequest {
        observation: failed_request(
            request_spec,
            timing,
            transport,
            Some(http),
            diagnostic,
            failure,
        ),
        accepted_rows: Vec::new(),
        failure_scope: Some("candidate_local"),
    }
}

fn failed_request(
    request_spec: &RequestSpec,
    timing: RequestTiming,
    transport: Option<https::TransportEvidence>,
    http: Option<HttpEvidence>,
    error_diagnostic: Option<FdsnErrorDiagnostic>,
    failure: Failure,
) -> RequestObservation {
    RequestObservation {
        request_id: request_spec.request_id.to_owned(),
        candidate_id: request_spec.expected.candidate_id.to_owned(),
        channel_family: request_spec.channel_family.to_owned(),
        url: request_spec.expected.url.to_owned(),
        canonical_request_sha256: request_spec.expected.request_sha256.to_owned(),
        started_at_utc: timing.started_at_utc,
        completed_at_utc: timing.completed_at_utc,
        started_monotonic_ns: timing.started_monotonic_ns,
        completed_monotonic_ns: timing.completed_monotonic_ns,
        duration_monotonic_ns: timing.duration_monotonic_ns,
        outcome: "failed".to_owned(),
        transport,
        http,
        error_diagnostic,
        row_count: 0,
        normalized_rows_sha256: sha256_hex(b"[]"),
        failure: Some(failure),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "candidate construction keeps timing, evidence, and aggregate inputs explicit"
)]
fn build_candidate(
    candidate: CandidateSpec,
    started_at_utc: &str,
    completed_at_utc: &str,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    response_bytes: u64,
    requests: Vec<RequestObservation>,
    rows: Vec<InventoryRow>,
    failure: Option<Failure>,
    complete: bool,
) -> Result<CandidateObservation, TaskError> {
    let (station_count, family_summaries, missing_families) = summarize_rows(&rows);
    let normalized_rows_sha256 = normalized_rows_sha256(&rows).map_err(TaskError::from)?;
    let duration_monotonic_ns = completed_monotonic_ns
        .checked_sub(started_monotonic_ns)
        .ok_or_else(|| TaskError::Audit("candidate monotonic clock regressed".to_owned()))?;
    let outcome = if complete {
        "complete"
    } else if rows.is_empty() {
        "failed_no_rows"
    } else {
        "failed_partial_rows_retained"
    };
    Ok(CandidateObservation {
        candidate_id: candidate.candidate_id.to_owned(),
        provider: candidate.provider.to_owned(),
        network: candidate.network.to_owned(),
        started_at_utc: started_at_utc.to_owned(),
        completed_at_utc: completed_at_utc.to_owned(),
        started_monotonic_ns,
        completed_monotonic_ns,
        duration_monotonic_ns,
        outcome: outcome.to_owned(),
        complete,
        response_bytes,
        requests,
        row_count: rows.len(),
        station_count,
        three_component_group_count: three_component_group_count(&rows)?,
        family_summaries: family_summaries
            .into_iter()
            .map(|summary| FamilySummary {
                family: summary.family,
                row_count: summary.row_count,
                station_count: summary.station_count,
            })
            .collect(),
        missing_families,
        sample_rate_summaries: sample_rate_summaries(&rows),
        normalized_rows_sha256,
        rows,
        failure,
    })
}

fn row_identity(row: &InventoryRow) -> (String, String, String, String, String, String) {
    (
        row.network.clone(),
        row.station.clone(),
        row.location.clone(),
        row.channel.clone(),
        row.start_time.clone(),
        row.end_time.clone(),
    )
}

type ComponentGroupIdentity = (String, String, String, String, String, String);

fn three_component_group_count(rows: &[InventoryRow]) -> Result<usize, TaskError> {
    let mut groups: BTreeMap<ComponentGroupIdentity, BTreeSet<u8>> = BTreeMap::new();
    for row in rows {
        let family = channel_family(&row.channel, &REGISTERED_CHANNEL_FAMILIES)
            .map_err(|error| TaskError::Audit(error.to_string()))?;
        let component =
            row.channel.as_bytes().get(2).copied().ok_or_else(|| {
                TaskError::Audit("validated channel lacks a component".to_owned())
            })?;
        groups
            .entry((
                row.network.clone(),
                row.station.clone(),
                row.location.clone(),
                family.to_owned(),
                row.start_time.clone(),
                row.end_time.clone(),
            ))
            .or_default()
            .insert(component);
    }
    Ok(groups
        .values()
        .filter(|components| components.len() >= 3)
        .count())
}

fn sample_rate_summaries(rows: &[InventoryRow]) -> Vec<SampleRateSummary> {
    let mut counts = BTreeMap::new();
    for row in rows {
        let count = counts.entry(row.sample_rate.clone()).or_insert(0_usize);
        *count = count.saturating_add(1);
    }
    counts
        .into_iter()
        .map(|(sample_rate, row_count)| SampleRateSummary {
            sample_rate,
            row_count,
        })
        .collect()
}

fn failure(
    candidate_id: &str,
    request_id: &str,
    stage: &str,
    category: &str,
    detail: &str,
    scope: &str,
) -> Failure {
    Failure {
        candidate_id: candidate_id.to_owned(),
        request_id: request_id.to_owned(),
        stage: stage.to_owned(),
        category: category.to_owned(),
        detail: detail.to_owned(),
        scope: scope.to_owned(),
        retryable: false,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    schema_version: String,
    protocol_version: String,
    registration_id: String,
    registration_sha256: String,
    source_review: Option<SourceReviewEvidenceRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    implementation_evidence: Option<ImplementationEvidenceRecord>,
    implementation_commit: String,
    worktree_clean_before_output: bool,
    execution_mode: String,
    evidence_class: String,
    network_access: bool,
    provider_bytes_received: bool,
    execution_host: ExecutionHost,
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
    registered_request_order: Vec<String>,
    requests_attempted: usize,
    total_response_bytes: u64,
    candidates: Vec<CandidateObservation>,
    failure_count: usize,
    failures: Vec<Failure>,
    executor_verdict: String,
    comparison_verdict: String,
    retention: Retention,
    qualification: Qualification,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceReviewEvidenceRecord {
    path: String,
    sha256: String,
    retrieved_at_utc: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImplementationEvidenceRecord {
    path: String,
    sha256: String,
    implementation_commit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionHost {
    operating_system: String,
    architecture: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CandidateObservation {
    candidate_id: String,
    provider: String,
    network: String,
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
    outcome: String,
    complete: bool,
    response_bytes: u64,
    requests: Vec<RequestObservation>,
    row_count: usize,
    station_count: usize,
    three_component_group_count: usize,
    family_summaries: Vec<FamilySummary>,
    missing_families: Vec<String>,
    sample_rate_summaries: Vec<SampleRateSummary>,
    normalized_rows_sha256: String,
    rows: Vec<InventoryRow>,
    failure: Option<Failure>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestObservation {
    request_id: String,
    candidate_id: String,
    channel_family: String,
    url: String,
    canonical_request_sha256: String,
    started_at_utc: String,
    completed_at_utc: String,
    started_monotonic_ns: u64,
    completed_monotonic_ns: u64,
    duration_monotonic_ns: u64,
    outcome: String,
    transport: Option<https::TransportEvidence>,
    http: Option<HttpEvidence>,
    error_diagnostic: Option<FdsnErrorDiagnostic>,
    row_count: usize,
    normalized_rows_sha256: String,
    failure: Option<Failure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FamilySummary {
    family: String,
    row_count: usize,
    station_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SampleRateSummary {
    sample_rate: String,
    row_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Failure {
    candidate_id: String,
    request_id: String,
    stage: String,
    category: String,
    detail: String,
    scope: String,
    retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retention {
    raw_http_response_persisted: bool,
    raw_http_response_sha256_persisted: bool,
    normalized_error_first_line_persisted_when_safe: bool,
    normalized_station_channel_metadata_persisted: bool,
    partial_candidate_rows_persisted: bool,
    dns_tls_http_phase_evidence_persisted: bool,
    certificate_bytes_persisted: bool,
    waveform_requested: bool,
    waveform_persisted: bool,
    credentials_persisted: bool,
    public_redistribution_authorized: bool,
}

impl Retention {
    fn frozen() -> Self {
        Self {
            raw_http_response_persisted: false,
            raw_http_response_sha256_persisted: true,
            normalized_error_first_line_persisted_when_safe: true,
            normalized_station_channel_metadata_persisted: true,
            partial_candidate_rows_persisted: true,
            dns_tls_http_phase_evidence_persisted: true,
            certificate_bytes_persisted: false,
            waveform_requested: false,
            waveform_persisted: false,
            credentials_persisted: false,
            public_redistribution_authorized: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Qualification {
    region_selected: bool,
    provider_qualified: bool,
    realtime_stream_inventory_claim: bool,
    latency_claim: bool,
    availability_claim: bool,
    raw_retention_rights_established: bool,
    earthquake_detector_exists: bool,
    warning_capability: bool,
    scientific_gate_satisfied: bool,
    public_candidate_gate_satisfied: bool,
}

impl Qualification {
    fn all_false() -> Self {
        Self {
            region_selected: false,
            provider_qualified: false,
            realtime_stream_inventory_claim: false,
            latency_claim: false,
            availability_claim: false,
            raw_retention_rights_established: false,
            earthquake_detector_exists: false,
            warning_capability: false,
            scientific_gate_satisfied: false,
            public_candidate_gate_satisfied: false,
        }
    }
}

fn validate_observation(observation: &Observation, lineage: &Lineage) -> Result<(), CompareError> {
    require_equal(
        "schema_version",
        &observation.schema_version,
        lineage.observation_schema_version,
    )?;
    require_equal(
        "protocol_version",
        &observation.protocol_version,
        lineage.protocol_version,
    )?;
    require_equal(
        "registration_id",
        &observation.registration_id,
        lineage.registration_id,
    )?;
    require_equal(
        "registration_sha256",
        &observation.registration_sha256,
        lineage.registration_sha256,
    )?;
    validate_sha256(&observation.registration_sha256, "registration_sha256")
        .map_err(task_error_to_compare)?;
    validate_commit_identifier(&observation.implementation_commit)
        .map_err(|detail| CompareError::new("implementation_commit", detail))?;
    let is_live = observation.execution_mode == lineage.live_execution_mode;
    if !is_live && observation.execution_mode != lineage.fixture_execution_mode {
        return Err(CompareError::new(
            "execution_mode",
            format!("{} execution mode is not recognized", lineage.label),
        ));
    }
    require_equal(
        "evidence_class",
        &observation.evidence_class,
        EVIDENCE_CLASS,
    )?;
    if is_live {
        if !observation.worktree_clean_before_output {
            return Err(CompareError::new(
                "worktree",
                format!(
                    "live {} observation was not started from a clean worktree",
                    lineage.label
                ),
            ));
        }
        let review = observation.source_review.as_ref().ok_or_else(|| {
            CompareError::new(
                "source_review",
                "live observation lacks source-review evidence",
            )
        })?;
        require_equal(
            "source_review.path",
            &review.path,
            lineage.source_review_path,
        )?;
        validate_sha256(&review.sha256, "source_review.sha256").map_err(task_error_to_compare)?;
        let _retrieved = validate_utc(&review.retrieved_at_utc, "source_review.retrieved_at_utc")?;
    } else if observation.source_review.is_some()
        || observation.network_access
        || observation.provider_bytes_received
    {
        return Err(CompareError::new(
            "fixture_boundary",
            "synthetic fixture claims source review, network access, or provider bytes",
        ));
    }
    if is_live {
        if let Some(expected_path) = lineage.implementation_evidence_path {
            let evidence = observation
                .implementation_evidence
                .as_ref()
                .ok_or_else(|| {
                    CompareError::new(
                        "implementation_evidence",
                        "live observation lacks required implementation evidence",
                    )
                })?;
            require_equal(
                "implementation_evidence.path",
                &evidence.path,
                expected_path,
            )?;
            validate_sha256(&evidence.sha256, "implementation_evidence.sha256")
                .map_err(task_error_to_compare)?;
            validate_commit_identifier(&evidence.implementation_commit)
                .map_err(|detail| CompareError::new("implementation_evidence.commit", detail))?;
        } else if observation.implementation_evidence.is_some() {
            return Err(CompareError::new(
                "implementation_evidence",
                "historical lineage unexpectedly contains implementation evidence",
            ));
        }
    } else if observation.implementation_evidence.is_some() {
        return Err(CompareError::new(
            "fixture_boundary",
            "synthetic fixture unexpectedly contains live implementation evidence",
        ));
    }
    if observation.execution_host.operating_system.is_empty()
        || observation.execution_host.architecture.is_empty()
    {
        return Err(CompareError::new(
            "execution_host",
            "execution host fields must be nonempty",
        ));
    }
    let _started = validate_utc(&observation.started_at_utc, "started_at_utc")?;
    let _completed = validate_utc(&observation.completed_at_utc, "completed_at_utc")?;
    validate_span(
        observation.started_monotonic_ns,
        observation.completed_monotonic_ns,
        observation.duration_monotonic_ns,
        "observation",
    )?;
    let expected_order = lineage
        .requests
        .iter()
        .map(|request| request.request_id.to_owned())
        .collect::<Vec<_>>();
    if observation.registered_request_order != expected_order {
        return Err(CompareError::new(
            "request_order",
            format!("registered request order differs from {}", lineage.label),
        ));
    }
    if observation.candidates.is_empty() || observation.candidates.len() > lineage.candidates.len()
    {
        return Err(CompareError::new(
            "candidate_count",
            format!(
                "{} observation has an invalid candidate count",
                lineage.label
            ),
        ));
    }

    let mut expected_failures = Vec::new();
    let mut response_total = 0_u64;
    let mut request_total = 0_usize;
    let mut network_access = false;
    let mut provider_bytes = false;
    let mut prior_global_failure = false;
    for (candidate_index, candidate) in observation.candidates.iter().enumerate() {
        if prior_global_failure {
            return Err(CompareError::new(
                "global_stop",
                "candidate exists after a global-stop failure",
            ));
        }
        let expected = lineage.candidates[candidate_index];
        validate_candidate(candidate, expected, is_live, lineage)?;
        request_total = request_total
            .checked_add(candidate.requests.len())
            .ok_or_else(|| CompareError::new("request_count", "request count overflow"))?;
        response_total = response_total
            .checked_add(candidate.response_bytes)
            .ok_or_else(|| CompareError::new("response_bytes", "response byte total overflow"))?;
        for request in &candidate.requests {
            if let Some(transport) = &request.transport {
                network_access |= transport.network_attempted();
                provider_bytes |= transport.provider_bytes_received();
            }
            if let Some(failure) = &request.failure {
                expected_failures.push(failure.clone());
                prior_global_failure |= failure.scope == "global";
            }
        }
    }
    if request_total != observation.requests_attempted
        || response_total != observation.total_response_bytes
        || expected_failures != observation.failures
        || observation.failure_count != observation.failures.len()
    {
        return Err(CompareError::new(
            "observation_totals",
            "request, response, or failure totals are inconsistent",
        ));
    }
    if is_live
        && (observation.network_access != network_access
            || observation.provider_bytes_received != provider_bytes)
    {
        return Err(CompareError::new(
            "provider_evidence",
            "network/provider-byte flags differ from request transport evidence",
        ));
    }
    let passed = observation.failures.is_empty()
        && observation.candidates.len() == lineage.candidates.len()
        && observation.requests_attempted == lineage.requests.len()
        && observation
            .candidates
            .iter()
            .all(|candidate| candidate.complete);
    require_equal(
        "executor_verdict",
        &observation.executor_verdict,
        if passed { "pass" } else { "fail" },
    )?;
    if passed && observation.duration_monotonic_ns >= TOTAL_DEADLINE_NS {
        return Err(CompareError::new(
            "total_deadline",
            "passing observation reached the frozen total deadline",
        ));
    }
    require_equal(
        "comparison_verdict",
        &observation.comparison_verdict,
        COMPARISON_VERDICT,
    )?;
    if observation.total_response_bytes > MAXIMUM_TOTAL_RESPONSE_BYTES {
        return Err(CompareError::new(
            "total_response_bytes",
            "observation exceeds the frozen total response bound",
        ));
    }
    if observation.retention != Retention::frozen()
        || observation.qualification != Qualification::all_false()
    {
        return Err(CompareError::new(
            "claim_boundary",
            "retention or qualification fields differ from the frozen all-false boundary",
        ));
    }
    Ok(())
}

fn validate_candidate(
    candidate: &CandidateObservation,
    expected: CandidateSpec,
    is_live: bool,
    lineage: &Lineage,
) -> Result<(), CompareError> {
    require_equal(
        "candidate_id",
        &candidate.candidate_id,
        expected.candidate_id,
    )?;
    require_equal("provider", &candidate.provider, expected.provider)?;
    require_equal("network", &candidate.network, expected.network)?;
    let _started = validate_utc(&candidate.started_at_utc, "candidate.started_at_utc")?;
    let _completed = validate_utc(&candidate.completed_at_utc, "candidate.completed_at_utc")?;
    validate_span(
        candidate.started_monotonic_ns,
        candidate.completed_monotonic_ns,
        candidate.duration_monotonic_ns,
        "candidate",
    )?;
    let expected_requests = &lineage.requests[expected.request_start..expected.request_end];
    if candidate.requests.is_empty() || candidate.requests.len() > expected_requests.len() {
        return Err(CompareError::new(
            "candidate_requests",
            "candidate has an invalid request count",
        ));
    }
    let mut response_bytes = 0_u64;
    let mut saw_failure = false;
    for (request, request_spec) in candidate.requests.iter().zip(expected_requests.iter()) {
        if saw_failure {
            return Err(CompareError::new(
                "request_after_failure",
                "candidate contains a request after its first failure",
            ));
        }
        validate_request_observation(request, request_spec, &candidate.rows, is_live, lineage)?;
        response_bytes = response_bytes
            .checked_add(request.http.as_ref().map_or(0, |http| http.response_bytes))
            .ok_or_else(|| CompareError::new("response_bytes", "candidate byte overflow"))?;
        saw_failure = request.failure.is_some();
    }
    if response_bytes != candidate.response_bytes
        || candidate.response_bytes > MAXIMUM_RESPONSE_BYTES_PER_CANDIDATE
    {
        return Err(CompareError::new(
            "candidate_response_bytes",
            "candidate response-byte total is inconsistent or out of bounds",
        ));
    }
    if candidate.rows.len() != candidate.row_count
        || candidate.rows.len() > MAXIMUM_ROWS_PER_CANDIDATE
        || !candidate
            .rows
            .windows(2)
            .all(|window| window[0] < window[1])
    {
        return Err(CompareError::new(
            "candidate_rows",
            "candidate rows are not unique, sorted, or bounded",
        ));
    }
    let limits = ParseLimits {
        expected_network: expected.network,
        channel_families: &REGISTERED_CHANNEL_FAMILIES,
        reference_start: OffsetDateTime::parse(lineage.reference_start, &Rfc3339)
            .map_err(|_| CompareError::new("reference_start", "compiled start is invalid"))?,
        reference_end: OffsetDateTime::parse(lineage.reference_end, &Rfc3339)
            .map_err(|_| CompareError::new("reference_end", "compiled end is invalid"))?,
        maximum_response_bytes: MAXIMUM_RESPONSE_BYTES_PER_CANDIDATE
            .try_into()
            .unwrap_or(usize::MAX),
        maximum_line_bytes: MAXIMUM_LINE_BYTES,
        maximum_rows: MAXIMUM_ROWS_PER_CANDIDATE,
    };
    for row in &candidate.rows {
        validate_inventory_row(row, limits)
            .map_err(|error| CompareError::new(error.category(), error.to_string()))?;
    }
    require_equal(
        "candidate.normalized_rows_sha256",
        &candidate.normalized_rows_sha256,
        &normalized_rows_sha256(&candidate.rows)?,
    )?;
    let (station_count, family_summaries, missing_families) = summarize_rows(&candidate.rows);
    let expected_family_summaries = family_summaries
        .into_iter()
        .map(|summary| FamilySummary {
            family: summary.family,
            row_count: summary.row_count,
            station_count: summary.station_count,
        })
        .collect::<Vec<_>>();
    if candidate.station_count != station_count
        || candidate.family_summaries != expected_family_summaries
        || candidate.missing_families != missing_families
        || candidate.sample_rate_summaries != sample_rate_summaries(&candidate.rows)
        || candidate.three_component_group_count
            != three_component_group_count(&candidate.rows).map_err(task_error_to_compare)?
    {
        return Err(CompareError::new(
            "candidate_summaries",
            "candidate summaries differ from normalized rows",
        ));
    }
    let expected_failure = candidate
        .requests
        .last()
        .and_then(|request| request.failure.clone());
    if candidate.failure != expected_failure {
        return Err(CompareError::new(
            "candidate_failure",
            "candidate failure differs from its final request",
        ));
    }
    let complete =
        candidate.requests.len() == expected_requests.len() && candidate.failure.is_none();
    if candidate.complete != complete {
        return Err(CompareError::new(
            "candidate_complete",
            "candidate completeness differs from request evidence",
        ));
    }
    if complete && candidate.duration_monotonic_ns >= CANDIDATE_DEADLINE_NS {
        return Err(CompareError::new(
            "candidate_deadline",
            "complete candidate reached the frozen candidate deadline",
        ));
    }
    let expected_outcome = if complete {
        "complete"
    } else if candidate.rows.is_empty() {
        "failed_no_rows"
    } else {
        "failed_partial_rows_retained"
    };
    require_equal("candidate.outcome", &candidate.outcome, expected_outcome)
}

fn validate_request_observation(
    request: &RequestObservation,
    expected: &RequestSpec,
    candidate_rows: &[InventoryRow],
    is_live: bool,
    lineage: &Lineage,
) -> Result<(), CompareError> {
    require_equal("request_id", &request.request_id, expected.request_id)?;
    require_equal(
        "request.candidate_id",
        &request.candidate_id,
        expected.expected.candidate_id,
    )?;
    require_equal(
        "request.channel_family",
        &request.channel_family,
        expected.channel_family,
    )?;
    require_equal("request.url", &request.url, expected.expected.url)?;
    require_equal(
        "request.sha256",
        &request.canonical_request_sha256,
        expected.expected.request_sha256,
    )?;
    validate_sha256(&request.canonical_request_sha256, "request sha256")
        .map_err(task_error_to_compare)?;
    let _started = validate_utc(&request.started_at_utc, "request.started_at_utc")?;
    let _completed = validate_utc(&request.completed_at_utc, "request.completed_at_utc")?;
    validate_span(
        request.started_monotonic_ns,
        request.completed_monotonic_ns,
        request.duration_monotonic_ns,
        "request",
    )?;
    if is_live {
        let transport = request.transport.as_ref().ok_or_else(|| {
            CompareError::new("request.transport", "live request lacks transport evidence")
        })?;
        https::validate_evidence(
            transport,
            https::EvidenceContract {
                expected_host: expected.expected.host,
                expected_url: expected.expected.url,
                maximum_header_bytes: MAXIMUM_HEADER_BYTES,
                maximum_response_bytes: MAXIMUM_RESPONSE_BYTES_PER_REQUEST,
            },
        )?;
        let maximum_wire_bytes = u64::try_from(MAXIMUM_RESPONSE_BYTES_PER_REQUEST)
            .unwrap_or(u64::MAX)
            .saturating_add(u64::try_from(MAXIMUM_HEADER_BYTES).unwrap_or(u64::MAX) * 2);
        if transport.http_bytes_received() > maximum_wire_bytes {
            return Err(CompareError::new(
                "request.transport_bytes",
                format!(
                    "request wire bytes exceed the {} per-request bound",
                    lineage.label
                ),
            ));
        }
    } else if request.transport.is_some() {
        return Err(CompareError::new(
            "fixture_transport",
            "synthetic request contains transport evidence",
        ));
    }
    if let Some(http) = &request.http {
        validate_http(http)?;
    }
    if let Some(diagnostic) = &request.error_diagnostic {
        validate_diagnostic(diagnostic, request.http.as_ref())?;
    }
    if let Some(failure) = &request.failure {
        validate_failure(failure, expected)?;
        if candidate_rows.iter().any(|row| {
            channel_family(&row.channel, &[expected.channel_family])
                .is_ok_and(|family| family == expected.channel_family)
        }) {
            return Err(CompareError::new(
                "failed_request_rows",
                "candidate retains rows attributed to its failed request",
            ));
        }
        if let Some(global_category) = request
            .http
            .as_ref()
            .and_then(classify_http_evidence_policy_failure)
        {
            if failure.scope != "global" || failure.category != global_category {
                return Err(CompareError::new(
                    "global_http_policy",
                    "HTTP global-stop evidence was downgraded or misclassified",
                ));
            }
        } else if failure.scope == "global"
            && !matches!(
                failure.category.as_str(),
                "total_deadline_exceeded" | "total_response_too_large"
            )
        {
            return Err(CompareError::new(
                "global_failure",
                "global failure is not derived from registered global-stop evidence",
            ));
        }
        if (failure.category == "candidate_deadline_exceeded" && failure.scope != "candidate_local")
            || (matches!(
                failure.category.as_str(),
                "total_deadline_exceeded" | "total_response_too_large"
            ) && failure.scope != "global")
        {
            return Err(CompareError::new(
                "failure_scope",
                "deadline or total-bound failure has the wrong scope",
            ));
        }
        if request.outcome != "failed"
            || request.row_count != 0
            || request.normalized_rows_sha256 != sha256_hex(b"[]")
        {
            return Err(CompareError::new(
                "failed_request",
                "failed request claims accepted rows or a success outcome",
            ));
        }
        return Ok(());
    }
    if request.error_diagnostic.is_some() {
        return Err(CompareError::new(
            "success_diagnostic",
            "successful request unexpectedly retains an error diagnostic",
        ));
    }
    let http = request.http.as_ref().ok_or_else(|| {
        CompareError::new("request.http", "successful request lacks HTTP evidence")
    })?;
    if classify_http_evidence_policy_failure(http).is_some()
        || !matches!(http.status, 200 | 204)
        || (http.status == 200
            && !http
                .media_type
                .as_deref()
                .is_some_and(super::super::is_plain_text_media_type))
        || (http.status == 204
            && (http.response_bytes != 0 || http.response_sha256 != sha256_hex(b"")))
    {
        return Err(CompareError::new(
            "successful_http",
            "successful request has an unregistered HTTP outcome",
        ));
    }
    let rows = candidate_rows
        .iter()
        .filter(|row| {
            channel_family(&row.channel, &[expected.channel_family])
                .is_ok_and(|family| family == expected.channel_family)
        })
        .cloned()
        .collect::<Vec<_>>();
    if request.row_count != rows.len()
        || request.normalized_rows_sha256 != normalized_rows_sha256(&rows)?
    {
        return Err(CompareError::new(
            "request_rows",
            "request row summary differs from candidate rows",
        ));
    }
    let status = http.status;
    let expected_outcome = if status == 204 {
        "no_content_204"
    } else if rows.is_empty() {
        "empty_inventory_200"
    } else {
        "inventory_rows"
    };
    require_equal("request.outcome", &request.outcome, expected_outcome)
}

fn validate_http(http: &HttpEvidence) -> Result<(), CompareError> {
    require_equal("http.version", &http.version, "HTTP/1.1")?;
    if !matches!(
        http.framing.as_str(),
        "content_length" | "chunked" | "connection_close"
    ) || http.header_bytes > MAXIMUM_HEADER_BYTES
        || http.header_fields > MAXIMUM_HEADER_FIELDS
        || http.response_bytes
            > u64::try_from(MAXIMUM_RESPONSE_BYTES_PER_REQUEST).unwrap_or(u64::MAX)
    {
        return Err(CompareError::new(
            "http_bounds",
            "HTTP evidence framing or bounds are invalid",
        ));
    }
    validate_sha256(&http.response_sha256, "http.response_sha256")
        .map_err(task_error_to_compare)?;
    if http.location_header_present
        || http.authentication_challenge_present
        || http.set_cookie_present
        || http.upgrade_present
        || http
            .content_encoding
            .as_deref()
            .is_some_and(|encoding| !encoding.eq_ignore_ascii_case(ACCEPT_ENCODING))
    {
        // These are valid only on a failed request; request validation enforces
        // the failure relationship while retaining the adverse header evidence.
    }
    Ok(())
}

fn validate_diagnostic(
    diagnostic: &FdsnErrorDiagnostic,
    http: Option<&HttpEvidence>,
) -> Result<(), CompareError> {
    let http = http.ok_or_else(|| {
        CompareError::new(
            "error_diagnostic",
            "diagnostic exists without HTTP evidence",
        )
    })?;
    if matches!(http.status, 200 | 204)
        || !http
            .media_type
            .as_deref()
            .is_some_and(super::super::is_plain_text_media_type)
        || diagnostic.observed_status != http.status
        || !matches!(
            diagnostic.kind.as_str(),
            "fdsn_error_first_line" | "unrecognized_or_unsafe"
        )
        || diagnostic
            .reason
            .as_ref()
            .is_some_and(|reason| reason.len() > MAXIMUM_ERROR_REASON_BYTES)
    {
        return Err(CompareError::new(
            "error_diagnostic",
            "normalized error diagnostic is inconsistent or out of bounds",
        ));
    }
    if diagnostic.kind == "unrecognized_or_unsafe"
        && (diagnostic.reason.is_some() || diagnostic.reason_truncated)
    {
        return Err(CompareError::new(
            "error_diagnostic",
            "unrecognized diagnostic retained provider text",
        ));
    }
    if diagnostic.kind == "fdsn_error_first_line" && diagnostic.reason.is_none() {
        return Err(CompareError::new(
            "error_diagnostic",
            "recognized diagnostic has no safe reason",
        ));
    }
    if let Some(reason) = &diagnostic.reason
        && (reason.is_empty()
            || !reason.bytes().all(|byte| {
                byte.is_ascii_alphanumeric()
                    || matches!(
                        byte,
                        b' ' | b'.' | b',' | b'_' | b'-' | b'(' | b')' | b'/' | b'\''
                    )
            }))
    {
        return Err(CompareError::new(
            "error_diagnostic",
            "diagnostic reason contains unsafe bytes",
        ));
    }
    Ok(())
}

fn validate_failure(failure: &Failure, expected: &RequestSpec) -> Result<(), CompareError> {
    require_equal(
        "failure.candidate_id",
        &failure.candidate_id,
        expected.expected.candidate_id,
    )?;
    require_equal(
        "failure.request_id",
        &failure.request_id,
        expected.request_id,
    )?;
    if failure.stage.is_empty()
        || failure.category.is_empty()
        || failure.detail.is_empty()
        || !matches!(failure.scope.as_str(), "candidate_local" | "global")
        || failure.retryable
    {
        return Err(CompareError::new(
            "failure",
            "failure fields are empty, retryable, or have an invalid scope",
        ));
    }
    Ok(())
}

fn validate_span(
    started: u64,
    completed: u64,
    duration: u64,
    field: &str,
) -> Result<(), CompareError> {
    if completed.checked_sub(started) != Some(duration) {
        return Err(CompareError::new(
            "monotonic_span",
            format!("{field} monotonic span is inconsistent"),
        ));
    }
    Ok(())
}

fn validate_utc(value: &str, field: &str) -> Result<OffsetDateTime, CompareError> {
    let timestamp = OffsetDateTime::parse(value, &Rfc3339)
        .map_err(|_| CompareError::new("utc_timestamp", format!("{field} is not RFC 3339")))?;
    let canonical = format_utc(timestamp)?;
    if canonical != value {
        return Err(CompareError::new(
            "utc_timestamp",
            format!("{field} is not canonical UTC"),
        ));
    }
    Ok(timestamp)
}

fn validate_sha256(value: &str, field: &str) -> Result<(), TaskError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(TaskError::Audit(format!(
            "{field} is not canonical lowercase SHA-256"
        )));
    }
    Ok(())
}

fn require_equal(field: &str, actual: &str, expected: &str) -> Result<(), CompareError> {
    if actual != expected {
        return Err(CompareError::new(
            "field_mismatch",
            format!("{field} differs from the frozen value"),
        ));
    }
    Ok(())
}

fn task_error_to_compare(error: TaskError) -> CompareError {
    CompareError::new("validation", error.to_string())
}

fn validate_observation_bytes(
    bytes: &[u8],
    lineage: &Lineage,
) -> Result<Observation, CompareError> {
    if bytes.len() > MAXIMUM_OBSERVATION_BYTES {
        return Err(CompareError::new(
            "observation_too_large",
            format!("{} observation exceeds its byte bound", lineage.label),
        ));
    }
    let observation: Observation = serde_json::from_slice(bytes).map_err(|source| {
        CompareError::new(
            "observation_json",
            format!("parse strict {} observation: {source}", lineage.label),
        )
    })?;
    validate_observation(&observation, lineage)?;
    Ok(observation)
}

fn write_observation(
    path: &Path,
    observation: &Observation,
    lineage: &Lineage,
) -> Result<(), TaskError> {
    let mut bytes = serde_json::to_vec_pretty(observation).map_err(|source| {
        TaskError::Audit(format!("serialize {} observation: {source}", lineage.label))
    })?;
    bytes.push(b'\n');
    let _validated = validate_observation_bytes(&bytes, lineage).map_err(TaskError::from)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|source| TaskError::Io("create successor observation", source))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|source| TaskError::Io("write successor observation", source))?;
    drop(file);
    let persisted = read_bounded_file(
        path,
        u64::try_from(MAXIMUM_OBSERVATION_BYTES).unwrap_or(u64::MAX),
    )
    .map_err(|source| TaskError::Io("read back successor observation", source))?;
    if persisted != bytes {
        return Err(TaskError::Audit(format!(
            "{} observation differs after durable file write",
            lineage.label
        )));
    }
    let _validated = validate_observation_bytes(&persisted, lineage).map_err(TaskError::from)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, sync::Mutex};

    use serde_json::Value;
    use tempfile::tempdir;

    use super::{
        CANDIDATES, CARGO_LOCK_SHA256, DependencyContractFile, ExecutionContext,
        FIXTURE_EXECUTION_MODE, FixtureTransport, ImplementationEvidenceDocument,
        ImplementationFileEvidence, ImplementationGateEvidence, LINEAGE_V3, LINEAGE_V4, LiveClock,
        ManualClock, Observation, Qualification, REGISTRATION_SHA256, REQUESTS, REQUESTS_V4,
        ROOT_MANIFEST_SHA256, ROOT_MANIFEST_SHA256_V4, Registration, SUCCESSOR_SOURCE_PATH,
        SourceReviewDocument, SourceReviewEntry, SuccessorAttempt, SuccessorTransport,
        XTASK_MANIFEST_SHA256, XTASK_MANIFEST_SHA256_V4, execute, http_response,
        parse_response_bytes, validate_dependency_contract, validate_dependency_contract_files,
        validate_implementation_evidence_document, validate_observation,
        validate_observation_bytes, validate_source_review_document, write_observation,
    };
    use crate::provider_audit::inventory_compare::{GitState, http1::ResponseLimits, sha256_hex};

    #[derive(Debug)]
    struct ScriptedTransport {
        attempts: VecDeque<SuccessorAttempt>,
        requested_urls: Vec<String>,
    }

    #[derive(Debug)]
    struct SequenceClock {
        utc: time::OffsetDateTime,
        monotonic_values: Mutex<VecDeque<u64>>,
    }

    impl SequenceClock {
        fn new(monotonic_values: Vec<u64>) -> Self {
            Self {
                utc: time::OffsetDateTime::parse(
                    super::FIXTURE_UTC,
                    &time::format_description::well_known::Rfc3339,
                )
                .expect("fixture UTC must parse"),
                monotonic_values: Mutex::new(monotonic_values.into()),
            }
        }
    }

    impl LiveClock for SequenceClock {
        fn monotonic_ns(&self) -> u64 {
            self.monotonic_values
                .lock()
                .expect("test clock mutex must not be poisoned")
                .pop_front()
                .expect("test clock must contain every monotonic reading")
        }

        fn utc_now(&self) -> time::OffsetDateTime {
            self.utc
        }
    }

    impl ScriptedTransport {
        fn new(attempts: Vec<SuccessorAttempt>) -> Self {
            Self {
                attempts: attempts.into(),
                requested_urls: Vec::new(),
            }
        }
    }

    impl SuccessorTransport for ScriptedTransport {
        fn get(&mut self, request: &super::LiveRequest<'_>) -> SuccessorAttempt {
            self.requested_urls.push(request.url.to_owned());
            self.attempts
                .pop_front()
                .expect("scripted version-3 transport must contain every attempt")
        }
    }

    fn root() -> std::path::PathBuf {
        super::super::super::super::super::workspace_root().expect("workspace root must resolve")
    }

    fn registration_for(lineage: &super::Lineage) -> Registration {
        Registration {
            sha256: lineage.registration_sha256.to_owned(),
            registered_at: time::OffsetDateTime::parse(
                "2026-08-13T04:12:18.588Z",
                &time::format_description::well_known::Rfc3339,
            )
            .expect("registration start must parse"),
            expires_at: time::OffsetDateTime::parse(
                "2026-08-20T23:59:59Z",
                &time::format_description::well_known::Rfc3339,
            )
            .expect("registration expiry must parse"),
            reference_start: time::OffsetDateTime::parse(
                super::REFERENCE_START,
                &time::format_description::well_known::Rfc3339,
            )
            .expect("reference start must parse"),
            reference_end: time::OffsetDateTime::parse(
                super::REFERENCE_END,
                &time::format_description::well_known::Rfc3339,
            )
            .expect("reference end must parse"),
        }
    }

    fn registration() -> Registration {
        registration_for(&LINEAGE_V3)
    }

    fn source_review_document_for(lineage: &super::Lineage) -> SourceReviewDocument {
        SourceReviewDocument {
            schema_version: lineage.source_review_schema_version.to_owned(),
            registration_id: lineage.registration_id.to_owned(),
            registration_sha256: lineage.registration_sha256.to_owned(),
            retrieved_at_utc: "2026-08-13T04:20:00Z".to_owned(),
            network_access: true,
            documents: lineage
                .expected_source_documents
                .iter()
                .map(|expected| SourceReviewEntry {
                    url: expected.url.to_owned(),
                    final_url: expected.url.to_owned(),
                    redirect_count: 0,
                    http_status: 200,
                    bytes: 1,
                    media_type: "text/html; charset=utf-8".to_owned(),
                    sha256: expected.registered_sha256.to_owned(),
                    registered_sha256: expected.registered_sha256.to_owned(),
                    changed_from_registration: false,
                    material_change_detected: false,
                    review: "No material endpoint, access, terms, rights, selector, limit, or retention change was identified."
                        .to_owned(),
                })
                .collect(),
            material_change_detected: false,
            review_verdict: "pass_for_registered_metadata_execution".to_owned(),
            claim_boundary: lineage.source_review_claim_boundary.to_owned(),
        }
    }

    fn source_review_document() -> SourceReviewDocument {
        source_review_document_for(&LINEAGE_V3)
    }

    fn write_implementation_file(
        root: &std::path::Path,
        path: &str,
        bytes: &[u8],
    ) -> ImplementationFileEvidence {
        let full_path = root.join(path);
        std::fs::create_dir_all(full_path.parent().expect("file path must have a parent"))
            .expect("implementation evidence parent must be created");
        std::fs::write(&full_path, bytes).expect("implementation evidence file must be written");
        ImplementationFileEvidence {
            path: path.to_owned(),
            bytes: u64::try_from(bytes.len()).expect("test bytes must fit u64"),
            sha256: sha256_hex(bytes),
        }
    }

    fn git_state() -> GitState {
        GitState {
            implementation_commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            worktree_clean_before_output: true,
        }
    }

    fn clock() -> ManualClock {
        ManualClock::new(
            time::OffsetDateTime::parse(
                super::FIXTURE_UTC,
                &time::format_description::well_known::Rfc3339,
            )
            .expect("fixture UTC must parse"),
        )
    }

    fn parsed_response(status: &str, headers: &[&str], body: &[u8]) -> SuccessorAttempt {
        let bytes = http_response(status, headers, body);
        let response = parse_response_bytes(
            &bytes,
            ResponseLimits {
                maximum_header_bytes: super::MAXIMUM_HEADER_BYTES,
                maximum_header_fields: super::MAXIMUM_HEADER_FIELDS,
                maximum_body_bytes: super::MAXIMUM_RESPONSE_BYTES_PER_REQUEST,
            },
        )
        .expect("scripted HTTP response must parse");
        SuccessorAttempt {
            transport: None,
            result: Ok(response),
        }
    }

    fn fixture_success(index: usize) -> SuccessorAttempt {
        let body = std::fs::read(root().join(REQUESTS[index].fixture_path))
            .expect("split fixture must be readable");
        parsed_response("200 OK", &["Content-Type: text/plain"], &body)
    }

    fn run_scripted_with_clock(
        attempts: Vec<SuccessorAttempt>,
        clock: &dyn LiveClock,
    ) -> (Observation, Vec<String>) {
        let mut transport = ScriptedTransport::new(attempts);
        let observation = execute(
            ExecutionContext {
                lineage: &LINEAGE_V3,
                registration: &registration(),
                source_review: None,
                implementation_evidence: None,
                git: &git_state(),
                execution_mode: FIXTURE_EXECUTION_MODE,
            },
            clock,
            &mut transport,
        )
        .expect("scripted version-3 observation must validate");
        (observation, transport.requested_urls)
    }

    fn run_scripted(attempts: Vec<SuccessorAttempt>) -> (Observation, Vec<String>) {
        run_scripted_with_clock(attempts, &clock())
    }

    fn fixture_observation() -> Observation {
        fixture_observation_for(&LINEAGE_V3)
    }

    fn fixture_observation_for(lineage: &super::Lineage) -> Observation {
        let root = root();
        let mut transport = FixtureTransport::load(&root, lineage).expect("fixtures must load");
        let registration = registration_for(lineage);
        let git = git_state();
        execute(
            ExecutionContext {
                lineage,
                registration: &registration,
                source_review: None,
                implementation_evidence: None,
                git: &git,
                execution_mode: lineage.fixture_execution_mode,
            },
            &clock(),
            &mut transport,
        )
        .expect("split fixture must pass")
    }

    #[test]
    fn registration_hash_and_exact_request_sequence_are_frozen() {
        assert_eq!(
            REGISTRATION_SHA256,
            "7306433fb84c80def4b4a7cb35b4546e6f6fe776ff9332378b1fcbc872ef94c5"
        );
        assert_eq!(REGISTRATION_SHA256.len(), 64);
        assert_eq!(
            [
                ROOT_MANIFEST_SHA256,
                CARGO_LOCK_SHA256,
                XTASK_MANIFEST_SHA256
            ],
            [
                "9cf0443b3986971afe3fe5e5cba3bf86502e8453a674ecffcd1260fc5dc041da",
                "bab0080c3de55c1ba347a7037d98c84e4e4aaf04258e669ca1781b534654a0a7",
                "a0934ad5cf3f8a09c3b5c567bc07ac705d5b85f024710b2200773a4e5b047a52"
            ]
        );
        assert_eq!(REQUESTS.len(), 8);
        assert_eq!(CANDIDATES.len(), 2);
        let unique = REQUESTS
            .iter()
            .map(|request| request.expected.request_sha256)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(unique.len(), REQUESTS.len());
        assert!(
            REQUESTS
                .iter()
                .all(|request| !request.expected.url.contains("%2C"))
        );
    }

    #[test]
    fn version_4_consumed_registration_and_suffix_free_requests_are_frozen() {
        let root = root();
        let registration = registration_for(&LINEAGE_V4);
        assert_eq!(registration.sha256, LINEAGE_V4.registration_sha256);
        assert_eq!(
            [
                ROOT_MANIFEST_SHA256_V4,
                CARGO_LOCK_SHA256,
                XTASK_MANIFEST_SHA256_V4,
            ],
            [
                "8860123223cf2adff96d170756002e289db74dbd3a385898052374b6927274d3",
                "bab0080c3de55c1ba347a7037d98c84e4e4aaf04258e669ca1781b534654a0a7",
                "d5252229512af32a8abf5ac73e5f2cce26131c80667a9cd46c513fab89c5c9f7",
            ]
        );
        assert_eq!(REQUESTS_V4.len(), 8);
        assert_eq!(LINEAGE_V4.expected_source_documents.len(), 10);
        let unique = REQUESTS_V4
            .iter()
            .map(|request| request.expected.request_sha256)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(unique.len(), REQUESTS_V4.len());
        for request in REQUESTS_V4 {
            assert!(!request.expected.url.contains("%3A00Z"));
            assert!(!request.expected.url.contains("00Z"));
            let canonical = format!("GET\n{}\n", request.expected.url);
            assert_eq!(
                sha256_hex(canonical.as_bytes()),
                request.expected.request_sha256
            );
        }
        assert!(
            REQUESTS
                .iter()
                .all(|request| request.expected.url.contains("%3A00Z"))
        );
        assert!(validate_dependency_contract(&root, &LINEAGE_V4).is_err());
    }

    #[test]
    fn version_4_fixture_is_suffix_free_canonical_and_schema_isolated() {
        let first = fixture_observation_for(&LINEAGE_V4);
        let second = fixture_observation_for(&LINEAGE_V4);
        assert_eq!(first.schema_version, LINEAGE_V4.observation_schema_version);
        assert_eq!(first.protocol_version, LINEAGE_V4.protocol_version);
        assert_eq!(first.registration_id, LINEAGE_V4.registration_id);
        assert_eq!(first.execution_mode, LINEAGE_V4.fixture_execution_mode);
        assert_eq!(first.executor_verdict, "pass");
        assert_eq!(first.requests_attempted, 8);
        assert!(first.candidates.iter().all(|candidate| candidate.complete));
        let timestamp_forms = first
            .candidates
            .iter()
            .flat_map(|candidate| candidate.rows.iter())
            .map(|row| row.start_time.as_str())
            .collect::<Vec<_>>();
        assert!(timestamp_forms.iter().all(|value| !value.ends_with('Z')));
        assert!(timestamp_forms.iter().any(|value| value.len() == 10));
        assert!(
            timestamp_forms
                .iter()
                .any(|value| value.ends_with(".123456"))
        );
        assert_eq!(
            serde_json::to_value(first.clone()).expect("first fixture must serialize"),
            serde_json::to_value(second).expect("second fixture must serialize")
        );
        validate_observation(&first, &LINEAGE_V4).expect("version-4 reader must accept fixture");
        assert!(validate_observation(&first, &LINEAGE_V3).is_err());

        let document = source_review_document_for(&LINEAGE_V4);
        validate_source_review_document(&document, &LINEAGE_V4)
            .expect("exact synthetic version-4 source review must validate");
        assert!(validate_source_review_document(&document, &LINEAGE_V3).is_err());
    }

    #[test]
    fn version_4_implementation_evidence_rechecks_exact_files_and_gates() {
        let directory = tempdir().expect("temporary directory must exist");
        let source = write_implementation_file(directory.path(), SUCCESSOR_SOURCE_PATH, b"source");
        let fixtures = LINEAGE_V4
            .requests
            .iter()
            .enumerate()
            .map(|(index, request)| {
                write_implementation_file(
                    directory.path(),
                    request.fixture_path,
                    format!("fixture-{index}").as_bytes(),
                )
            })
            .collect::<Vec<_>>();
        let fixture_result = write_implementation_file(
            directory.path(),
            LINEAGE_V4.fixture_output_path,
            b"fixture-result",
        );
        let document = ImplementationEvidenceDocument {
            schema_version: "eew.fdsn-successor-v4-implementation/1".to_owned(),
            registration_id: LINEAGE_V4.registration_id.to_owned(),
            registration_sha256: LINEAGE_V4.registration_sha256.to_owned(),
            implementation_commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            recorded_at_utc: "2026-08-13T07:30:00Z".to_owned(),
            evidence_classes: [
                "official_standard_derived_synthetic_fixture",
                "synthetic_fault_injection",
                "component_only",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            network_access: false,
            provider_access: false,
            waveform_access: false,
            dependencies_introduced: false,
            implementation_source: source,
            fixtures,
            fixture_result,
            quality_gates: [
                "cargo test -p xtask provider_audit::inventory_compare::live::successor::tests",
                "cargo xtask provider-audit compare-inventory-fixture --registration internal/audits/2026-08-13-two-region-inventory-comparison-registration-v4.json --output internal/evidence/reports/2026-08-13-two-region-inventory-comparison-split-fixture-v4.json",
                "cargo xtask ci",
            ]
            .into_iter()
            .map(|command| ImplementationGateEvidence {
                command: command.to_owned(),
                outcome: "pass".to_owned(),
                details: "synthetic test gate passed".to_owned(),
            })
            .collect(),
            qualification: Qualification::all_false(),
        };
        validate_implementation_evidence_document(directory.path(), &document, &LINEAGE_V4)
            .expect("exact implementation evidence must validate");

        let mut value =
            serde_json::to_value(&document).expect("implementation evidence must serialize");
        value["unexpected"] = Value::Bool(true);
        assert!(serde_json::from_value::<ImplementationEvidenceDocument>(value).is_err());

        std::fs::write(
            directory.path().join(LINEAGE_V4.requests[0].fixture_path),
            b"changed",
        )
        .expect("temporary fixture mutation must write");
        assert!(
            validate_implementation_evidence_document(directory.path(), &document, &LINEAGE_V4)
                .is_err()
        );
    }

    #[test]
    fn dependency_and_source_review_preconditions_fail_closed() {
        let directory = tempdir().expect("temporary directory must exist");
        std::fs::create_dir_all(directory.path().join("xtask"))
            .expect("temporary xtask directory must exist");
        let contents = [
            ("Cargo.toml", b"root manifest".as_slice()),
            ("Cargo.lock", b"lock file".as_slice()),
            ("xtask/Cargo.toml", b"xtask manifest".as_slice()),
        ];
        for (path, bytes) in contents {
            std::fs::write(directory.path().join(path), bytes)
                .expect("synthetic dependency contract file must be written");
        }
        let root_hash = sha256_hex(b"root manifest");
        let lock_hash = sha256_hex(b"lock file");
        let xtask_hash = sha256_hex(b"xtask manifest");
        let contract = [
            DependencyContractFile {
                path: "Cargo.toml",
                expected_sha256: &root_hash,
            },
            DependencyContractFile {
                path: "Cargo.lock",
                expected_sha256: &lock_hash,
            },
            DependencyContractFile {
                path: "xtask/Cargo.toml",
                expected_sha256: &xtask_hash,
            },
        ];
        validate_dependency_contract_files(directory.path(), &contract, &LINEAGE_V3)
            .expect("exact synthetic dependency contract must pass");
        std::fs::write(directory.path().join("Cargo.lock"), b"changed")
            .expect("temporary lockfile must change");
        assert!(
            validate_dependency_contract_files(directory.path(), &contract, &LINEAGE_V3).is_err()
        );
        assert!(validate_dependency_contract(&root(), &LINEAGE_V3).is_err());

        let document = source_review_document();
        validate_source_review_document(&document, &LINEAGE_V3)
            .expect("exact version-3 source review must validate");
        let mut value =
            serde_json::to_value(document).expect("synthetic source review must serialize");
        value["unexpected"] = Value::Bool(true);
        assert!(serde_json::from_value::<SourceReviewDocument>(value).is_err());
    }

    #[test]
    fn split_fixture_is_serial_complete_and_deterministic() {
        let first = fixture_observation();
        let second = fixture_observation();
        assert_eq!(first.executor_verdict, "pass");
        assert_eq!(first.requests_attempted, 8);
        assert_eq!(first.candidates.len(), 2);
        assert!(first.candidates.iter().all(|candidate| candidate.complete));
        assert!(
            first
                .candidates
                .iter()
                .all(|candidate| candidate.row_count == 12)
        );
        assert!(
            first
                .candidates
                .iter()
                .all(|candidate| candidate.three_component_group_count == 4)
        );
        assert!(!first.network_access);
        assert!(!first.provider_bytes_received);
        assert_eq!(
            serde_json::to_value(first).expect("first fixture must serialize"),
            serde_json::to_value(second).expect("second fixture must serialize")
        );
    }

    #[test]
    fn candidate_local_failure_preserves_partial_rows_and_runs_second_candidate() {
        let attempts = vec![
            fixture_success(0),
            parsed_response(
                "400 Bad Request",
                &["Content-Type: text/plain"],
                b"Error 400: Query rejected.\nRequest details must not persist.\n",
            ),
            fixture_success(4),
            fixture_success(5),
            fixture_success(6),
            fixture_success(7),
        ];
        let (observation, requested_urls) = run_scripted(attempts);
        assert_eq!(observation.executor_verdict, "fail");
        assert_eq!(observation.requests_attempted, 6);
        assert_eq!(observation.candidates.len(), 2);
        assert_eq!(
            observation.candidates[0].outcome,
            "failed_partial_rows_retained"
        );
        assert_eq!(observation.candidates[0].row_count, 3);
        assert!(observation.candidates[1].complete);
        assert_eq!(observation.failures[0].scope, "candidate_local");
        assert_eq!(
            observation.candidates[0].requests[1]
                .error_diagnostic
                .as_ref()
                .and_then(|diagnostic| diagnostic.reason.as_deref()),
            Some("Query rejected.")
        );
        assert_eq!(requested_urls.len(), 6);
        assert_eq!(requested_urls[2], REQUESTS[4].expected.url);
    }

    #[test]
    fn global_rate_limit_stops_all_remaining_requests() {
        let attempts = vec![parsed_response(
            "429 Too Many Requests",
            &["Content-Type: text/plain"],
            b"Error 429: Too many requests.\n",
        )];
        let (observation, requested_urls) = run_scripted(attempts);
        assert_eq!(observation.requests_attempted, 1);
        assert_eq!(observation.candidates.len(), 1);
        assert_eq!(observation.failures[0].scope, "global");
        assert_eq!(
            observation.failures[0].category,
            "access_control_or_rate_limit"
        );
        assert_eq!(requested_urls, vec![REQUESTS[0].expected.url]);
    }

    #[test]
    fn candidate_local_first_request_failure_still_runs_independent_candidate() {
        let attempts = vec![
            parsed_response(
                "500 Server Error",
                &["Content-Type: text/plain"],
                b"Error 500: Temporary service fault.\n",
            ),
            fixture_success(4),
            fixture_success(5),
            fixture_success(6),
            fixture_success(7),
        ];
        let (observation, requested_urls) = run_scripted(attempts);
        assert_eq!(observation.requests_attempted, 5);
        assert_eq!(observation.candidates[0].row_count, 0);
        assert!(observation.candidates[1].complete);
        assert_eq!(requested_urls[1], REQUESTS[4].expected.url);
    }

    #[test]
    fn candidate_deadline_is_local_and_total_deadline_is_global() {
        let candidate_clock = SequenceClock::new(vec![
            0,
            1,
            2,
            45_000_000_001,
            45_000_000_002,
            45_000_000_003,
            45_000_000_004,
            45_000_000_005,
            45_000_000_006,
            45_000_000_007,
            45_000_000_008,
            45_000_000_009,
            45_000_000_010,
        ]);
        let (candidate_observation, requested_urls) = run_scripted_with_clock(
            vec![
                fixture_success(0),
                fixture_success(4),
                fixture_success(5),
                fixture_success(6),
                fixture_success(7),
            ],
            &candidate_clock,
        );
        assert_eq!(candidate_observation.requests_attempted, 5);
        assert_eq!(candidate_observation.failures[0].scope, "candidate_local");
        assert_eq!(
            candidate_observation.failures[0].category,
            "candidate_deadline_exceeded"
        );
        assert_eq!(candidate_observation.candidates[0].row_count, 0);
        assert!(candidate_observation.candidates[1].complete);
        assert_eq!(requested_urls[1], REQUESTS[4].expected.url);

        let total_clock = SequenceClock::new(vec![0, 1, 2, 90_000_000_000]);
        let (total_observation, requested_urls) =
            run_scripted_with_clock(vec![fixture_success(0)], &total_clock);
        assert_eq!(total_observation.requests_attempted, 1);
        assert_eq!(total_observation.candidates.len(), 1);
        assert_eq!(total_observation.failures[0].scope, "global");
        assert_eq!(
            total_observation.failures[0].category,
            "total_deadline_exceeded"
        );
        assert_eq!(requested_urls, vec![REQUESTS[0].expected.url]);
    }

    #[test]
    fn strict_reader_rederives_global_policy_and_error_shape() {
        let (mut global, _) = run_scripted(vec![parsed_response(
            "429 Too Many Requests",
            &["Content-Type: text/plain"],
            b"Error 429: Too many requests.\n",
        )]);
        global.failures[0].scope = "candidate_local".to_owned();
        global.candidates[0]
            .failure
            .as_mut()
            .expect("candidate must retain failure")
            .scope = "candidate_local".to_owned();
        global.candidates[0].requests[0]
            .failure
            .as_mut()
            .expect("request must retain failure")
            .scope = "candidate_local".to_owned();
        assert!(validate_observation(&global, &LINEAGE_V3).is_err());

        let (mut diagnostic, _) = run_scripted(vec![
            parsed_response(
                "400 Bad Request",
                &["Content-Type: text/plain"],
                b"Error 400: Bad request.\n",
            ),
            fixture_success(4),
            fixture_success(5),
            fixture_success(6),
            fixture_success(7),
        ]);
        diagnostic.candidates[0].requests[0]
            .error_diagnostic
            .as_mut()
            .expect("request must retain a normalized diagnostic")
            .reason = None;
        assert!(validate_observation(&diagnostic, &LINEAGE_V3).is_err());
    }

    #[test]
    fn strict_result_reader_and_create_new_writer_reject_mutation() {
        let observation = fixture_observation();
        let mut value = serde_json::to_value(&observation).expect("fixture must serialize");
        value
            .as_object_mut()
            .expect("observation is an object")
            .insert("unexpected".to_owned(), Value::Bool(true));
        let bytes = serde_json::to_vec(&value).expect("mutated value must serialize");
        assert!(validate_observation_bytes(&bytes, &LINEAGE_V3).is_err());

        let directory = tempdir().expect("temporary directory must exist");
        let path = directory.path().join("observation.json");
        write_observation(&path, &observation, &LINEAGE_V3)
            .expect("first create-new write must pass");
        assert!(write_observation(&path, &observation, &LINEAGE_V3).is_err());
    }

    #[test]
    fn derived_claim_and_retention_fields_cannot_be_upgraded() {
        let mut observation = fixture_observation();
        observation.qualification.region_selected = true;
        assert!(validate_observation(&observation, &LINEAGE_V3).is_err());

        let mut observation = fixture_observation();
        observation.retention.raw_http_response_persisted = true;
        assert!(validate_observation(&observation, &LINEAGE_V3).is_err());
    }
}
