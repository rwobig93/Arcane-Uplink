import { useState } from "react";
import { withTheme } from "../../../../.ladle/decorators";
import { Modal } from "./Modal";

export default { title: "Modal" };

function Demo() {
  const [open, setOpen] = useState(true);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        Open modal
      </button>
      <Modal
        open={open}
        onClose={() => setOpen(false)}
        title="Confirm Action"
        footer={<button onClick={() => setOpen(false)}>Close</button>}
      >
        <p>Are you sure you want to proceed?</p>
      </Modal>
    </>
  );
}

export const Arcane = () => <Demo />;
Arcane.decorators = [withTheme("arcane")];

export const Hologram = () => <Demo />;
Hologram.decorators = [withTheme("hologram")];

export const HighContrast = () => <Demo />;
HighContrast.decorators = [withTheme("high-contrast")];
