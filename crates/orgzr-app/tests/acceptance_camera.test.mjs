// spec: docs/specs/desktop-and-camera.md
// Acceptance tests of the scan loop (IF-9): `scan` and `refused` from ui/camera.js, with a fake
// camera, reader and user. Run with `node --test`.
import assert from "node:assert/strict";
import { test } from "node:test";

const camera = () => import(new URL("../ui/camera.js", import.meta.url));
const tick = () => new Promise((resolve) => setImmediate(resolve));
const image = (name) => ({ width: 1, luma: name });

/**
 * The arguments of `scan` and what happened to them. `frames` are the answers of `frame()` in order,
 * `texts` maps an image to what is read in it; the `during*` hooks run while the call is pending.
 */
function rig({ frames = [], texts = {}, duringOpen, duringPause, duringRead } = {}) {
  const seen = { opened: 0, closed: 0, frames: 0, read: [], reading: 0, mostReading: 0, pauses: 0 };
  let pausing = false;
  const user = {
    here: true,
    leave() {
      this.here = false;
    },
  };
  const camera = {
    frame() {
      assert.equal(seen.closed, 0, "frame() after close()");
      assert.equal(pausing, false, "frame() before the end of pause()");
      // A loop that never ends would hang the run.
      if (++seen.frames > 50) user.leave();
      return frames.shift() ?? null;
    },
    close() {
      seen.closed++;
    },
  };
  const args = {
    async open() {
      await tick();
      duringOpen?.(user);
      seen.opened++;
      return camera;
    },
    async read(frame) {
      seen.read.push(frame);
      seen.mostReading = Math.max(seen.mostReading, ++seen.reading);
      await tick();
      duringRead?.(user);
      seen.reading--;
      return texts[frame.luma] ?? null;
    },
    async pause() {
      seen.pauses++;
      pausing = true;
      await tick();
      duringPause?.(user);
      pausing = false;
    },
    wanted: () => user.here,
  };
  return { args, camera, seen };
}

test("test_ac58_the_text_of_the_third_image_is_returned_and_the_camera_closed", async () => {
  const { scan } = await camera();
  const { args, seen } = rig({
    frames: [null, image("blank"), image("code"), image("after")],
    texts: { code: "orgzr1:abc", after: "too far" },
  });
  assert.equal(await scan(args), "orgzr1:abc");
  assert.deepEqual(seen.read, [image("blank"), image("code")]);
  assert.equal(seen.mostReading, 1);
  assert.equal(seen.closed, 1);
  assert.ok(seen.pauses >= 1, "pause() is awaited between two images");
});

test("test_ac59_a_user_who_leaves_while_the_camera_opens_gets_null", async () => {
  const { scan } = await camera();
  const { args, seen } = rig({
    frames: [image("code")],
    texts: { code: "orgzr1:abc" },
    duringOpen: (user) => user.leave(),
  });
  assert.equal(await scan(args), null);
  assert.equal(seen.opened, 1);
  assert.equal(seen.closed, 1);
});

test("test_ac59_a_user_who_leaves_between_two_images_gets_null", async () => {
  const { scan } = await camera();
  const { args, seen } = rig({
    frames: [image("blank"), image("code")],
    texts: { code: "orgzr1:abc" },
    duringPause: (user) => user.leave(),
  });
  assert.equal(await scan(args), null);
  assert.deepEqual(seen.read, [image("blank")]);
  assert.equal(seen.closed, 1);
});

test("test_ac59_a_text_read_after_the_user_left_is_dropped", async () => {
  const { scan } = await camera();
  const { args, seen } = rig({
    frames: [image("code")],
    texts: { code: "orgzr1:abc" },
    duringRead: (user) => user.leave(),
  });
  assert.equal(await scan(args), null);
  assert.equal(seen.read.length, 1);
  assert.equal(seen.closed, 1);
});

test("test_ac60_a_failing_open_rejects_with_its_error", async () => {
  const { scan } = await camera();
  const error = new DOMException("denied", "NotAllowedError");
  const { args, seen } = rig();
  args.open = () => Promise.reject(error);
  await assert.rejects(scan(args), (thrown) => thrown === error);
  assert.equal(seen.read.length, 0);
  assert.equal(seen.closed, 0);
});

test("test_ac60_a_failing_frame_rejects_with_its_error_and_closes_the_camera", async () => {
  const { scan } = await camera();
  const error = new Error("frame");
  const { args, camera: device, seen } = rig();
  device.frame = () => {
    throw error;
  };
  await assert.rejects(scan(args), (thrown) => thrown === error);
  assert.equal(seen.closed, 1);
});

test("test_ac60_a_failing_read_rejects_with_its_error_and_closes_the_camera", async () => {
  const { scan } = await camera();
  const error = new Error("read");
  const { args, seen } = rig({ frames: [image("code")] });
  args.read = () => Promise.reject(error);
  await assert.rejects(scan(args), (thrown) => thrown === error);
  assert.equal(seen.closed, 1);
});

test("test_ac61_a_refusal_by_the_user_or_the_system_is_recognised", async () => {
  const { refused } = await camera();
  assert.equal(refused(new DOMException("x", "NotAllowedError")), true);
  assert.equal(refused(new DOMException("x", "SecurityError")), true);
});

test("test_ac61_any_other_failure_is_not_a_refusal", async () => {
  const { refused } = await camera();
  assert.equal(refused(new DOMException("x", "NotFoundError")), false);
  assert.equal(refused(new DOMException("x", "NotReadableError")), false);
  assert.equal(refused(new Error("x")), false);
});
