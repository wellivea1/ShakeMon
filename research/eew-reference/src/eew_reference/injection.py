"""Deterministic packet and sensor fault injection with an audit ledger.

Every mutation records a ledger entry. A scenario that injects faults without a
ledger cannot be used as evidence, because the difference between a detector
missing a real signal and a detector missing a signal that injection removed
would be unrecoverable after the fact.

Selection is index-based and explicit rather than randomly sampled, so a
replayed scenario mutates exactly the same packets on every machine.
"""

from __future__ import annotations

from dataclasses import dataclass, field, replace
from typing import Literal

from .canonical import canonical_sha256

FaultKind = Literal[
    "drop",
    "duplicate",
    "delay",
    "bounded_reorder",
    "clock_shift",
    "component_outage",
    "provider_outage",
    "gain_error",
    "wrong_orientation",
    "metadata_epoch_mismatch",
    "clipping",
    "stuck_samples",
]


@dataclass(frozen=True, slots=True)
class Packet:
    """One bounded waveform packet from a provider."""

    packet_id: str
    provider: str
    station: str
    channel: str
    start_time_s: float
    sample_rate_hz: float
    samples: tuple[float, ...]
    metadata_epoch_id: str
    orientation_azimuth_deg: float
    gain: float = 1.0

    def describe(self) -> dict[str, object]:
        """Return the serializable packet."""
        return {
            "packet_id": self.packet_id,
            "provider": self.provider,
            "station": self.station,
            "channel": self.channel,
            "start_time_s": self.start_time_s,
            "sample_rate_hz": self.sample_rate_hz,
            "samples": list(self.samples),
            "metadata_epoch_id": self.metadata_epoch_id,
            "orientation_azimuth_deg": self.orientation_azimuth_deg,
            "gain": self.gain,
        }


@dataclass(frozen=True, slots=True)
class FaultOperation:
    """A declared mutation applied to a selected subset of packets."""

    kind: FaultKind
    #: Packets whose index satisfies ``index % stride == offset`` are selected.
    stride: int = 1
    offset: int = 0
    #: Interpretation depends on ``kind``: seconds for delay and clock shift,
    #: a multiplicative factor for gain error, degrees for orientation, and an
    #: absolute amplitude limit for clipping.
    magnitude: float = 0.0
    #: Restricts selection to one station, channel, or provider when set.
    station: str | None = None
    channel: str | None = None
    provider: str | None = None

    def selects(self, index: int, packet: Packet) -> bool:
        """Return whether this operation applies to ``packet`` at ``index``."""
        if self.stride < 1:
            message = "stride must be at least one"
            raise ValueError(message)
        if index % self.stride != self.offset % self.stride:
            return False
        if self.station is not None and packet.station != self.station:
            return False
        if self.channel is not None and packet.channel != self.channel:
            return False
        return not (self.provider is not None and packet.provider != self.provider)


@dataclass(frozen=True, slots=True)
class LedgerEntry:
    """One recorded mutation."""

    sequence: int
    kind: FaultKind
    packet_id: str
    detail: dict[str, object]


@dataclass
class InjectionResult:
    """Mutated packets and the ledger describing every change."""

    packets: list[Packet] = field(default_factory=list)
    ledger: list[LedgerEntry] = field(default_factory=list)

    def ledger_describe(self) -> list[dict[str, object]]:
        """Return the serializable ledger."""
        return [
            {
                "sequence": entry.sequence,
                "kind": entry.kind,
                "packet_id": entry.packet_id,
                "detail": entry.detail,
            }
            for entry in self.ledger
        ]

    def ledger_hash(self) -> str:
        """Canonical SHA-256 of the ledger."""
        return canonical_sha256(self.ledger_describe())


def _apply_one(
    packet: Packet, operation: FaultOperation
) -> tuple[list[Packet], dict[str, object]]:
    """Apply one operation to one packet, returning replacements and detail."""
    kind = operation.kind

    if kind == "drop":
        return [], {"removed": True}

    if kind in {"component_outage", "provider_outage"}:
        return [], {"removed": True, "scope": kind}

    if kind == "duplicate":
        copy = replace(packet, packet_id=f"{packet.packet_id}-dup")
        return [packet, copy], {"duplicate_packet_id": copy.packet_id}

    if kind in {"delay", "clock_shift"}:
        shifted = replace(
            packet, start_time_s=packet.start_time_s + operation.magnitude
        )
        detail: dict[str, object] = {"shift_s": operation.magnitude}
        if kind == "clock_shift":
            detail["affects_sample_times_only"] = True
        return [shifted], detail

    if kind == "gain_error":
        scaled = replace(
            packet,
            samples=tuple(value * operation.magnitude for value in packet.samples),
            gain=packet.gain * operation.magnitude,
        )
        return [scaled], {"gain_factor": operation.magnitude}

    if kind == "wrong_orientation":
        rotated = replace(
            packet,
            orientation_azimuth_deg=(
                packet.orientation_azimuth_deg + operation.magnitude
            )
            % 360.0,
        )
        return [rotated], {
            "declared_azimuth_deg": rotated.orientation_azimuth_deg,
            "true_azimuth_deg": packet.orientation_azimuth_deg,
        }

    if kind == "metadata_epoch_mismatch":
        mismatched = replace(
            packet, metadata_epoch_id=f"{packet.metadata_epoch_id}-mismatch"
        )
        return [mismatched], {"declared_epoch": mismatched.metadata_epoch_id}

    if kind == "clipping":
        limit = abs(operation.magnitude)
        clipped = tuple(max(-limit, min(limit, value)) for value in packet.samples)
        affected = sum(
            1
            for original, new in zip(packet.samples, clipped, strict=True)
            if original != new
        )
        return [replace(packet, samples=clipped)], {
            "limit": limit,
            "clipped_samples": affected,
        }

    if kind == "stuck_samples":
        held = packet.samples[0] if packet.samples else 0.0
        return [replace(packet, samples=tuple(held for _ in packet.samples))], {
            "held_value": held,
            "sample_count": len(packet.samples),
        }

    if kind == "bounded_reorder":
        return [packet], {"deferred_to_stream_stage": True}

    message = f"unhandled fault kind: {kind}"
    raise ValueError(message)


def inject(packets: list[Packet], operations: list[FaultOperation]) -> InjectionResult:
    """Apply operations in declared order, recording every mutation."""
    result = InjectionResult(packets=list(packets))
    sequence = 0

    for operation in operations:
        if operation.kind == "bounded_reorder":
            selected = [
                index
                for index, packet in enumerate(result.packets)
                if operation.selects(index, packet)
            ]
            window = max(1, int(operation.magnitude))
            reordered = list(result.packets)
            for index in selected:
                target = min(index + window, len(reordered) - 1)
                if target != index:
                    moved = reordered.pop(index)
                    reordered.insert(target, moved)
                    result.ledger.append(
                        LedgerEntry(
                            sequence=sequence,
                            kind="bounded_reorder",
                            packet_id=moved.packet_id,
                            detail={"from_index": index, "to_index": target},
                        )
                    )
                    sequence += 1
            result.packets = reordered
            continue

        rebuilt: list[Packet] = []
        for index, packet in enumerate(result.packets):
            if not operation.selects(index, packet):
                rebuilt.append(packet)
                continue
            replacements, detail = _apply_one(packet, operation)
            rebuilt.extend(replacements)
            result.ledger.append(
                LedgerEntry(
                    sequence=sequence,
                    kind=operation.kind,
                    packet_id=packet.packet_id,
                    detail=detail,
                )
            )
            sequence += 1
        result.packets = rebuilt

    return result
