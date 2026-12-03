"""CPU-only synthetic correlation tests for the passive FidelityFX observer."""
from copy import deepcopy
import unittest

from ffx_passive_observation import ObservationError, analyze


def key(serial, epoch=1, subresource=(0, 0, 0)):
    return {
        "device": "adapter",
        "serial": serial,
        "allocation_epoch": epoch,
        "subresource": None if subresource is None else list(subresource),
    }


def access(identity, kind, resource, *after, queue="direct", executed=True, region="whole"):
    return {
        "id": identity,
        "kind": kind,
        "after": list(after),
        "resource": resource,
        "region": region,
        "recording": {"list": f"list-{identity}", "generation": 1, "queue": queue, "ordinal": 0},
        "executed": executed,
        "proof": f"synthetic:{identity}",
    }


def bundle(*events, output_region="whole"):
    data = {
        "version": 1,
        "session": "test-capture",
        "coverage": {"complete": True, "dropped": 0},
        "events": list(events),
        "dispatches": [{
            "context": {"id": "context", "generation": 3},
            "dispatch_id": "frame-dispatch",
            "entry_event": "entry",
            "writer_event": "writer",
            "slots": [],
            "motion_scale": [1280.0, -720.0],
            "jitter_bits": [2147483648, 0],
        }],
    }
    for index in range(7):
        resource = {0: key(10), 2: key(20), 6: key(60)}.get(index)
        data["dispatches"][0]["slots"].append({
            "index": index,
            "present": resource is not None,
            "guest": {"id": f"guest-{index}", "generation": 2} if resource else None,
            "ffx_description": [index, 4, 5, 6, 7, 8, 9, 10],
            "ffx_state": 0x40 + index,
            "host": {
                "key": resource,
                "region": output_region if index == 6 else "whole",
            } if resource else None,
        })
    return data


def entry(*after):
    return {"id": "entry", "kind": "dispatch", "after": list(after)}


def result(data):
    return analyze(data)["dispatches"][0]


class PassiveObservationTests(unittest.TestCase):
    def test_sparse_seven_slots_survive_and_input_producer_precedes_dispatch(self):
        data = bundle(
            access("actual-read", "shader_read", key(60), "writer"),
            access("writer", "write", key(60), "entry"),
            entry("color"),
            access("color", "write", key(10)),
        )
        analysis = result(data)
        dispatch = analysis["dispatch"]
        self.assertEqual(dispatch, data["dispatches"][0])
        self.assertEqual([slot["index"] for slot in dispatch["slots"]], list(range(7)))
        self.assertEqual([s["index"] for s in dispatch["slots"] if not s["present"]], [1, 3, 4, 5])
        self.assertEqual(dispatch["slots"][1]["ffx_description"], [1, 4, 5, 6, 7, 8, 9, 10])
        self.assertEqual(dispatch["slots"][1]["ffx_state"], 0x41)
        self.assertEqual(analysis["input_producers"], ["color", None, None, None, None, None, None])
        self.assertEqual(analysis["output"]["writer"], "writer")
        self.assertEqual(analysis["output"]["first_confirmed_read"], "actual-read")
        self.assertEqual(analysis["output"]["first_actual_read"], "actual-read")

    def test_bind_remains_candidate_even_with_execution_shaped_metadata(self):
        data = bundle(
            entry(),
            access("writer", "write", key(60), "entry"),
            access("srv-bind", "bind", key(60), "writer"),
            access("actual-read", "shader_read", key(60), "srv-bind"),
            access("later-read", "shader_read", key(60), "actual-read"),
        )
        output = result(data)["output"]
        self.assertEqual(output["binding_candidates"], ["srv-bind"])
        self.assertEqual(output["confirmed_read_candidates"], ["actual-read"])
        self.assertNotEqual(output["first_actual_read"], "srv-bind")
        self.assertEqual(output["first_confirmed_read"], "actual-read")

    def test_unordered_confirmed_reads_have_no_unique_first(self):
        data = bundle(
            access("direct-read", "shader_read", key(60), "writer"),
            access("copy-read", "copy_read", key(60), "writer", queue="copy"),
            access("writer", "write", key(60), "entry"),
            entry(),
        )
        output = result(data)["output"]
        self.assertCountEqual(output["confirmed_read_candidates"], ["direct-read", "copy-read"])
        self.assertIsNone(output["first_confirmed_read"])
        self.assertIsNone(output["first_actual_read"])

    def test_a_trace_gap_prevents_promotion_to_first_actual(self):
        data = bundle(
            entry(),
            access("writer", "write", key(60), "entry"),
            access("actual-read", "shader_read", key(60), "writer"),
        )
        data["coverage"] = {"complete": False, "dropped": 2}
        output = result(data)["output"]
        self.assertIsNone(output["first_actual_read"])
        self.assertTrue(output["issues"])

    def test_other_allocation_and_subresource_do_not_consume_selected_output(self):
        data = bundle(
            entry(),
            access("writer", "write", key(60), "entry"),
            access("reused", "shader_read", key(60, epoch=2), "writer"),
            access("different-plane", "shader_read", key(60, subresource=(0, 0, 1)), "reused"),
            access("actual-read", "shader_read", key(60), "different-plane"),
        )
        output = result(data)["output"]
        self.assertEqual(output["confirmed_read_candidates"], ["actual-read"])
        self.assertEqual(output["first_actual_read"], "actual-read")

    def test_intervening_write_severs_output_read_attribution(self):
        data = bundle(
            entry(),
            access("writer", "write", key(60), "entry"),
            access("overwrite", "write", key(60), "writer"),
            access("unrelated-value", "shader_read", key(60), "overwrite"),
        )
        output = result(data)["output"]
        self.assertIsNone(output["first_confirmed_read"])
        self.assertIsNone(output["first_actual_read"])
        self.assertNotIn("unrelated-value", output["confirmed_read_candidates"])

    def test_missing_or_unexecuted_writer_never_yields_confirmed_read(self):
        for writer in (
            access("writer", "write", key(60), "entry", executed=False),
            access("writer", "possible_write", key(60), "entry"),
        ):
            with self.subTest(writer_kind=writer["kind"], executed=writer["executed"]):
                data = bundle(
                    entry(),
                    writer,
                    access("read", "shader_read", key(60), "writer"),
                )
                output = result(data)["output"]
                self.assertIsNone(output["writer"])
                self.assertIsNone(output["first_confirmed_read"])
                self.assertIsNone(output["first_actual_read"])

    def test_unknown_cross_queue_order_or_subresource_does_not_prove_first_actual(self):
        for candidate in (
            access("uncertain", "copy_read", key(60), queue="copy"),
            access("uncertain", "shader_read", key(60, subresource=None), "writer"),
        ):
            with self.subTest(resource=candidate["resource"], after=candidate["after"]):
                data = bundle(
                    entry(),
                    access("writer", "write", key(60), "entry"),
                    candidate,
                    access("actual-read", "shader_read", key(60), "writer"),
                )
                output = result(data)["output"]
                self.assertNotIn("uncertain", output["confirmed_read_candidates"])
                self.assertIsNone(output["first_actual_read"])

    def test_copy_tracks_present_only_through_explicit_content_lineage(self):
        copied = access("copied", "write", key(70), "copy-read")
        copied["source_read"] = "copy-read"
        data = bundle(
            access("present", "present", key(70), "copied"),
            access("other-present", "present", key(80), "copied"),
            copied,
            access("copy-read", "copy_read", key(60), "writer"),
            access("writer", "write", key(60), "entry"),
            entry(),
        )
        output = result(data)["output"]
        self.assertEqual(output["first_actual_read"], "copy-read")
        self.assertEqual(output["present_events"], ["present"])

    def test_disjoint_half_open_regions_neither_consume_nor_overwrite_output(self):
        roi, adjacent = [0, 0, 16, 16], [16, 0, 32, 16]
        data = bundle(
            entry(),
            access("writer", "write", key(60), "entry", region=roi),
            access("adjacent-read", "shader_read", key(60), "writer", region=adjacent),
            access("adjacent-write", "write", key(60), "adjacent-read", region=adjacent),
            access("roi-read", "shader_read", key(60), "adjacent-write", region=roi),
            output_region=roi,
        )
        output = result(data)["output"]
        self.assertEqual(output["confirmed_read_candidates"], ["roi-read"])
        self.assertEqual(output["first_actual_read"], "roi-read")

    def test_present_slot_preserves_raw_fields_with_no_stable_identity(self):
        data = bundle(entry(), access("writer", "write", key(60), "entry"))
        slot = data["dispatches"][0]["slots"][0]
        slot.update(guest=None, host=None, guest_address="synthetic-address")
        observed = result(data)
        self.assertEqual(observed["dispatch"]["slots"][0], slot)
        self.assertIsNone(observed["input_producers"][0])

    def test_unknown_access_region_cannot_become_first_actual(self):
        data = bundle(
            entry(),
            access("writer", "write", key(60), "entry"),
            access("unknown-rect", "shader_read", key(60), "writer", region=None),
            access("copy-read", "copy_read", key(60), "unknown-rect"),
        )
        output = result(data)["output"]
        self.assertEqual(output["first_confirmed_read"], "copy-read")
        self.assertIsNone(output["first_actual_read"])

    def test_invalid_schema_is_rejected(self):
        data = bundle(entry(), access("writer", "write", key(60), "entry"))
        wrong_version = deepcopy(data)
        wrong_version["version"] = 0
        missing_slot = deepcopy(data)
        missing_slot["dispatches"][0]["slots"].pop(1)
        shifted_index = deepcopy(data)
        shifted_index["dispatches"][0]["slots"][1]["index"] = 0
        bad_raw_description = deepcopy(data)
        bad_raw_description["dispatches"][0]["slots"][0]["ffx_description"].append(11)
        duplicate_event = deepcopy(data)
        duplicate_event["events"].append(duplicate_event["events"][0])
        cyclic_order = deepcopy(data)
        cyclic_order["events"][0]["after"] = ["writer"]
        for invalid in (wrong_version, missing_slot, shifted_index, bad_raw_description,
                        duplicate_event, cyclic_order):
            with self.subTest(invalid=invalid):
                with self.assertRaises(ObservationError):
                    analyze(invalid)


if __name__ == "__main__":
    unittest.main()
