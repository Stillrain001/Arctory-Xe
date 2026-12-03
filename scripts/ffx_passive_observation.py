"""Validate and correlate a normalized FFX observation bundle without D3D12.

The producer supplies only adjudicated happens-before edges in "after".
Array order, timestamps, bindings and a successful FFX return do not establish
GPU use. See docs/diagnostics/xess-sr-passive-observation.md for the contract.
"""

import argparse
from collections import defaultdict
from graphlib import CycleError, TopologicalSorter
import json
import math
from pathlib import Path
import sys

MAX_BYTES = 16 * 1024 * 1024
MAX_EVENTS = 4096
MAX_DISPATCHES = 64
READS = frozenset({"shader_read", "copy_read", "compose_read"})
WRITES = frozenset({"write", "possible_write"})
KINDS = READS | WRITES | {"dispatch", "bind", "present"}


class ObservationError(ValueError):
    """Observation data violates the normalized bundle contract."""


def require(condition, message):
    if not condition:
        raise ObservationError(message)


def obj(value, label):
    require(isinstance(value, dict), f"{label} must be an object")
    return value


def text(value, label):
    require(isinstance(value, str) and bool(value.strip()), f"{label} must be a nonempty string")
    return value


def uint(value, label, bits=64):
    require(type(value) is int and 0 <= value < 1 << bits, f"{label} must be uint{bits}")
    return value


def array(value, label, length=None):
    require(isinstance(value, list), f"{label} must be an array")
    if length is not None:
        require(len(value) == length, f"{label} must have {length} entries")
    return value


def instance(value, label):
    data = obj(value, label)
    return text(data.get("id"), f"{label}.id"), uint(data.get("generation"), f"{label}.generation")


def resource_key(value, label):
    if value is None:
        return None
    data = obj(value, label)
    sub = data.get("subresource")
    if sub is not None:
        sub = tuple(uint(x, f"{label}.subresource coordinate", 32)
                    for x in array(sub, f"{label}.subresource", 3))
    return (
        text(data.get("device"), f"{label}.device"),
        uint(data.get("serial"), f"{label}.serial"),
        uint(data.get("allocation_epoch"), f"{label}.allocation_epoch"),
        sub,
    )


def exact(key):
    return key is not None and key[3] is not None


def region(value, label):
    if value is None or value == "whole":
        return value
    rect = tuple(uint(v, f"{label} coordinate", 32) for v in array(value, label, 4))
    require(rect[0] < rect[2] and rect[1] < rect[3], f"{label} must be a nonempty half-open rectangle")
    return rect


def intersect(left, right):
    if left is None or right is None:
        return None
    if left == "whole":
        return right
    if right == "whole":
        return left
    x0, y0 = max(left[0], right[0]), max(left[1], right[1])
    x1, y1 = min(left[2], right[2]), min(left[3], right[3])
    return (x0, y0, x1, y1) if x0 < x1 and y0 < y1 else ()


def validated_slots(dispatch, label):
    slots = array(dispatch.get("slots"), f"{label}.slots", 7)
    keys = []
    for index, item in enumerate(slots):
        field = f"{label}.slots[{index}]"
        slot = obj(item, field)
        require(uint(slot.get("index"), f"{field}.index") == index,
                f"{field} must preserve original slot index {index}")
        present = slot.get("present")
        require(type(present) is bool, f"{field}.present must be a boolean")
        for word in array(slot.get("ffx_description"), f"{field}.ffx_description", 8):
            uint(word, f"{field}.ffx_description word", 32)
        uint(slot.get("ffx_state"), f"{field}.ffx_state", 32)
        guest = slot.get("guest")
        host = slot.get("host")
        if guest is not None:
            instance(guest, f"{field}.guest")
        if not present:
            require(guest is None and host is None, f"{field} is absent but has a resource")
        key, rect = None, None
        if host is not None:
            host = obj(host, f"{field}.host")
            key = resource_key(host.get("key"), f"{field}.host.key")
            rect = region(host.get("region"), f"{field}.host.region")
        keys.append((key, rect))
    return keys


class Evidence:
    def __init__(self, records):
        self.events = {}
        self.keys = {}
        self.regions = {}
        self.proven = set()
        self.by_allocation = defaultdict(list)
        self.unresolved = []
        self.by_source = defaultdict(list)
        graph = {}
        for item in records:
            event = obj(item, "event")
            event_id = text(event.get("id"), "event.id")
            require(event_id not in self.events, f"duplicate event {event_id}")
            kind = text(event.get("kind"), f"{event_id}.kind")
            require(kind in KINDS, f"{event_id}: unsupported event kind {kind}")
            parents = [text(ref, f"{event_id}.after reference")
                       for ref in array(event.get("after"), f"{event_id}.after")]
            graph[event_id] = parents
            self.events[event_id] = event
            key = resource_key(event.get("resource"), f"{event_id}.resource")
            self.keys[event_id] = key
            self.regions[event_id] = region(event.get("region"), f"{event_id}.region")
            if kind != "dispatch":
                if key is None:
                    self.unresolved.append(event_id)
                else:
                    self.by_allocation[key[:3]].append(event_id)
            source_read = event.get("source_read")
            if source_read is not None:
                require(kind == "write", f"{event_id}: source_read is only valid on a write")
                self.by_source[text(source_read, f"{event_id}.source_read")].append(event_id)
            recording = event.get("recording")
            if recording is not None:
                recording = obj(recording, f"{event_id}.recording")
                for label in ("list", "queue"):
                    if recording.get(label) is not None:
                        text(recording[label], f"{event_id}.recording.{label}")
                for label in ("generation", "ordinal"):
                    if recording.get(label) is not None:
                        uint(recording[label], f"{event_id}.recording.{label}")
            executed = event.get("executed", False)
            require(type(executed) is bool, f"{event_id}.executed must be a boolean")
            proof = event.get("proof")
            if proof is not None:
                text(proof, f"{event_id}.proof")
            if (executed and proof and exact(key) and recording is not None
                    and all(recording.get(f) is not None for f in ("list", "generation", "queue", "ordinal"))):
                self.proven.add(event_id)

        for child, parents in graph.items():
            for parent in parents:
                require(parent in graph, f"{child}: unknown predecessor {parent}")
        for source in self.by_source:
            require(source in self.events and self.kind(source) in READS,
                    f"unknown or invalid source read {source}")
        try:
            order = list(TopologicalSorter(graph).static_order())
        except CycleError as exc:
            raise ObservationError("event dependencies contain a cycle") from exc
        self.bits = {}
        self.ancestors = {}
        for position, event_id in enumerate(order):
            self.bits[event_id] = 1 << position
            ancestors = 0
            for parent in graph[event_id]:
                ancestors |= self.bits[parent] | self.ancestors[parent]
            self.ancestors[event_id] = ancestors
        self.order = order
        self.descendants = dict.fromkeys(order, 0)
        self.writer_masks = defaultdict(int)
        for child in reversed(order):
            for parent in graph[child]:
                self.descendants[parent] |= self.bits[child] | self.descendants[child]
            if self.kind(child) in WRITES:
                self.writer_masks[self.keys[child]] |= self.bits[child]

    def before(self, earlier, later):
        return bool(self.bits[earlier] & self.ancestors[later])

    def kind(self, event_id):
        return self.events[event_id]["kind"]

    def related(self, key):
        # Unknown subresources can overlap; they can prevent a conclusion but
        # cannot be promoted to an exact match.
        events = [i for i in self.by_allocation.get(key[:3], [])
                  if self.keys[i][3] in (None, key[3])]
        return events + self.unresolved

    def may_overlap(self, event, rect):
        return self.keys[event] is None or intersect(self.regions[event], rect) != ()

    def clobbered(self, writer, read, rect):
        key = self.keys[writer]
        writers = self.writer_masks[key] | self.writer_masks[(*key[:3], None)] | self.writer_masks[None]
        candidates = writers & ~(self.bits[writer] | self.ancestors[writer] | self.descendants[read])
        while candidates:
            bit = candidates & -candidates
            if self.may_overlap(self.order[bit.bit_length() - 1], rect):
                return True
            candidates ^= bit
        return False

    def consumers(self, writer, rect, kinds):
        key = self.keys[writer]
        result = []
        for event in self.related(key):
            if (self.kind(event) not in kinds or event not in self.proven
                    or self.keys[event] != key or not self.before(writer, event)):
                continue
            area = intersect(self.regions[event], rect)
            if area and not self.clobbered(writer, event, area):
                result.append(event)
        return result

    def input_producer(self, slot, entry):
        key, rect = slot
        if not exact(key) or rect is None:
            return None
        writers = [i for i in self.related(key)
                   if self.kind(i) == "write" and i in self.proven and self.keys[i] == key
                   and self.before(i, entry) and intersect(self.regions[i], rect) == rect
                   and not self.clobbered(i, entry, rect)]
        return writers[0] if len(writers) == 1 else None

    def presents(self, writer, rect):
        # A derived write needs an explicit source access. Shared dimensions,
        # adjacent commands and a matching Present format establish no lineage.
        pending = [(writer, rect)]
        visited = set()
        presents = set()
        while pending:
            current, area = pending.pop()
            if (current, area) in visited:
                continue
            visited.add((current, area))
            for read in self.consumers(current, area, READS | {"present"}):
                if self.kind(read) == "present":
                    presents.add(read)
                # A transformation might use only a subset of its source read.
                # Continue when the read's entire declared region is covered.
                elif intersect(area, self.regions[read]) == self.regions[read]:
                    pending.extend((derived, self.regions[derived])
                                   for derived in self.by_source.get(read, [])
                                   if derived in self.proven and self.before(read, derived))
        return sorted(presents)

    def output(self, slot, entry, writer, complete):
        key, rect = slot
        result = {
            "writer": None, "first_confirmed_read": None, "first_actual_read": None,
            "confirmed_read_candidates": [], "binding_candidates": [], "present_events": [],
            "issues": [],
        }
        issues = result["issues"]
        if not complete:
            issues.append("capture coverage is incomplete or records were dropped")
        if not exact(key) or rect is None:
            issues.append("output host identity, subresource or region is unresolved")
            return result
        if (writer is None or writer not in self.proven or self.kind(writer) != "write"
                or self.keys[writer] != key or intersect(self.regions[writer], rect) != rect
                or not self.before(entry, writer)):
            issues.append("output writer lacks exact, executed coverage ordered after this dispatch")
            return result
        result["writer"] = writer
        nearby = [i for i in self.related(key)
                  if not self.before(i, writer) and self.may_overlap(i, rect)]
        result["binding_candidates"] = sorted(i for i in nearby if self.kind(i) == "bind")
        reads = self.consumers(writer, rect, READS)
        read_mask = sum(self.bits[event] for event in reads)
        earliest = sorted(i for i in reads if not (self.ancestors[i] & read_mask))
        result["confirmed_read_candidates"] = earliest
        if len(earliest) == 1:
            first = earliest[0]
            result["first_confirmed_read"] = first
            if any(i != first and self.kind(i) in (READS | {"bind"})
                   and not self.before(first, i) for i in nearby):
                issues.append("an earlier or unordered candidate still needs access or ordering evidence")
            elif complete:
                result["first_actual_read"] = first
        elif earliest:
            issues.append("confirmed consumers are unordered")
        else:
            issues.append("no exact, ordered, executed read of the output writer was established")
        if complete:
            result["present_events"] = self.presents(writer, rect)
        return result


def analyze(bundle):
    """Return evidence-backed IDs with the original, uncompressed dispatches."""
    bundle = obj(bundle, "bundle")
    require(type(bundle.get("version")) is int and bundle["version"] == 1,
            "unsupported observation version")
    session = text(bundle.get("session"), "session")
    coverage = obj(bundle.get("coverage"), "coverage")
    complete = coverage.get("complete")
    require(type(complete) is bool, "coverage.complete must be a boolean")
    complete &= uint(coverage.get("dropped"), "coverage.dropped") == 0
    records = array(bundle.get("events"), "events")
    require(len(records) <= MAX_EVENTS, f"too many events (maximum {MAX_EVENTS})")
    dispatches = array(bundle.get("dispatches"), "dispatches")
    require(0 < len(dispatches) <= MAX_DISPATCHES, f"expected 1–{MAX_DISPATCHES} dispatches")
    evidence = Evidence(records)
    seen_dispatches = set()
    seen_entries = set()
    seen_writers = set()
    results = []
    for item in dispatches:
        dispatch = obj(item, "dispatch")
        entry = text(dispatch.get("entry_event"), "dispatch.entry_event")
        dispatch_id = text(dispatch.get("dispatch_id"), "dispatch.dispatch_id")
        context = instance(dispatch.get("context"), f"{dispatch_id}.context")
        unique = (*context, dispatch_id)
        require(unique not in seen_dispatches, f"duplicate context/dispatch {unique}")
        require(entry in evidence.events and evidence.kind(entry) == "dispatch",
                f"{dispatch_id}: missing or invalid entry event")
        require(entry not in seen_entries, f"dispatch entry event reused: {entry}")
        seen_dispatches.add(unique)
        seen_entries.add(entry)
        keys = validated_slots(dispatch, dispatch_id)
        writer = dispatch.get("writer_event")
        if writer is not None:
            writer = text(writer, f"{dispatch_id}.writer_event")
            require(writer in evidence.events, f"{dispatch_id}: unknown writer event {writer}")
            require(writer not in seen_writers, f"dispatch writer event reused: {writer}")
            seen_writers.add(writer)
        producers = [evidence.input_producer(key, entry) if complete else None for key in keys[:6]]
        results.append({
            "dispatch": dispatch,
            "input_producers": producers + [None],
            "output": evidence.output(keys[6], entry, writer, complete),
        })
    return {"version": 1, "session": session, "coverage": coverage, "dispatches": results}


def no_duplicate_keys(pairs):
    data = {}
    for key, value in pairs:
        require(key not in data, f"duplicate JSON key {key}")
        data[key] = value
    return data


def invalid_constant(value):
    raise ObservationError(f"non-finite JSON value {value}; preserve raw float bits instead")


def finite_float(value):
    converted = float(value)
    if not math.isfinite(converted):
        invalid_constant(value)
    return converted


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path, help="normalized observation JSON")
    args = parser.parse_args(argv)
    try:
        with args.bundle.open("rb") as stream:
            data = stream.read(MAX_BYTES + 1)
        require(len(data) <= MAX_BYTES, "observation file exceeds 16 MiB")
        bundle = json.loads(data.decode("utf-8-sig"), object_pairs_hook=no_duplicate_keys,
                            parse_constant=invalid_constant, parse_float=finite_float)
        print(json.dumps(analyze(bundle), indent=2, allow_nan=False))
    except (OSError, ValueError, RecursionError) as exc:
        print(f"FFX observation: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
