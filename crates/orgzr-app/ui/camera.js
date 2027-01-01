// The scan loop (IF-9). No DOM here: viewfinder.js is the real camera, the tests give a fake one.

/** The text of the first code read, or null once `wanted()` is false. */
export async function scan({ open, read, pause, wanted }) {
  const camera = await open();
  try {
    while (wanted()) {
      const image = camera.frame();
      const text = image ? await read(image) : null;
      // A text read after the user left is dropped.
      if (!wanted()) break;
      if (text != null) return text;
      await pause();
    }
    return null;
  } finally {
    camera.close();
  }
}

/** Whether `error`, thrown by open(), means that the user or the system refused the camera. */
export function refused(error) {
  return ["NotAllowedError", "SecurityError"].includes(error?.name);
}
