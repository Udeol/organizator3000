// spec: docs/specs/desktop-and-camera.md
// Acceptance tests of the scan loop (IF-9): `scan` and `refused` from ui/camera.js, with a fake
// camera, reader and user, and of the camera of the page: `openCamera` from ui/viewfinder.js, with
// fake browser globals. Run with `node --test`.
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

function fakeStream() {
  const track = {
    kind: "video",
    readyState: "live",
    stops: 0,
    stop() {
      this.stops++;
      this.readyState = "ended";
    },
    addEventListener() {},
    removeEventListener() {},
  };
  const tracks = () => [track];
  return { track, getTracks: tracks, getVideoTracks: tracks };
}

/** A `video` element that has an image, 4 x 2 pixels, as soon as it is given a stream. */
const fakeVideo = () => ({ srcObject: null, videoWidth: 4, videoHeight: 2, async play() {} });

/**
 * Opens the camera of the page with a fake `navigator.mediaDevices` and `document`, which stay in
 * place until the end of the test `t`.
 */
async function openFake(t, video, stream) {
  const context = {
    canvas: null,
    drawImage() {},
    getImageData: (x, y, width, height) => ({ data: new Uint8ClampedArray(4 * width * height) }),
  };
  const globals = {
    navigator: { mediaDevices: { getUserMedia: async () => stream } },
    document: {
      createElement() {
        const canvas = { width: 0, height: 0, getContext: () => context };
        context.canvas = canvas;
        return canvas;
      },
    },
  };
  for (const [name, value] of Object.entries(globals)) {
    const before = Object.getOwnPropertyDescriptor(globalThis, name);
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
    t.after(() => {
      if (before) Object.defineProperty(globalThis, name, before);
      else delete globalThis[name];
    });
  }
  const { openCamera } = await import(new URL("../ui/viewfinder.js", import.meta.url));
  return openCamera(video, () => true);
}

test("test_ac66_a_frame_of_an_ended_video_track_throws", async (t) => {
  const stream = fakeStream();
  const device = await openFake(t, fakeVideo(), stream);
  assert.equal(device.frame()?.width, 2, "no image while the track is live");
  // Taken by the system or another app: ended without `stop()`, the last image still there.
  stream.track.readyState = "ended";
  assert.throws(() => device.frame());
});

test("test_ac67_close_stops_the_tracks_and_takes_the_image_off_the_screen", async (t) => {
  const stream = fakeStream();
  const video = fakeVideo();
  const device = await openFake(t, video, stream);
  assert.equal(video.srcObject, stream);
  device.close();
  assert.equal(stream.track.stops, 1);
  assert.equal(video.srcObject, null);
});

test("test_ac67_close_leaves_the_stream_of_a_later_camera_on_the_screen", async (t) => {
  const stream = fakeStream();
  const video = fakeVideo();
  const device = await openFake(t, video, stream);
  const later = fakeStream();
  video.srcObject = later;
  device.close();
  assert.equal(stream.track.stops, 1);
  assert.equal(video.srcObject, later);
  assert.equal(later.track.stops, 0);
});
