// The camera of the web view, as `scan` of camera.js wants it: what is shown is what is read.

const CONSTRAINTS = {
  audio: false,
  video: { facingMode: "environment", width: { ideal: 1280 }, height: { ideal: 960 } },
};
// Reading the pixels of a whole image takes a third of a second on a phone.
const MAX_SIDE = 800;

function base64(bytes) {
  let text = "";
  // By chunks: a call takes a limited number of arguments.
  for (let i = 0; i < bytes.length; i += 0x8000) {
    text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(text);
}

function grey(rgba) {
  const luma = new Uint8Array(rgba.length / 4);
  for (let i = 0; i < luma.length; i++) {
    luma[i] = (77 * rgba[4 * i] + 150 * rgba[4 * i + 1] + 29 * rgba[4 * i + 2]) >> 8;
  }
  return luma;
}

/** The central square of the image, as the square `video` shows it; null until there is one. */
function squareOf(video, context) {
  const { videoWidth, videoHeight } = video;
  const side = Math.min(videoWidth, videoHeight);
  if (!side) return null;
  const width = Math.min(side, MAX_SIDE);
  context.canvas.width = context.canvas.height = width;
  const [left, top] = [(videoWidth - side) / 2, (videoHeight - side) / 2];
  context.drawImage(video, left, top, side, side, 0, 0, width, width);
  return { width, luma: base64(grey(context.getImageData(0, 0, width, width).data)) };
}

/** Opens the back camera and shows it in `video`, unless `wanted()` is false by then. */
export async function openCamera(video, wanted) {
  const stream = await navigator.mediaDevices.getUserMedia(CONSTRAINTS);
  const close = () => {
    stream.getTracks().forEach((track) => track.stop());
    // Unless a later camera took the element over: its image stays.
    if (video.srcObject === stream) video.srcObject = null;
  };
  const context = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
  try {
    // The permission may be answered after the user left, when `video` belongs to a later scan.
    if (wanted()) {
      video.srcObject = stream;
      await video.play();
    }
  } catch (error) {
    close();
    throw error;
  }
  const frame = () => {
    // Taken by the system or another app: the last image would be read forever.
    if (stream.getVideoTracks()[0].readyState === "ended") throw new Error("camera lost");
    return squareOf(video, context);
  };
  return { frame, close };
}
