export class WebInputController {
  constructor(canvas, cs16Web, { onGesture } = {}) {
    this.canvas = canvas;
    this.cs16Web = cs16Web;
    this.onGesture = onGesture || (() => {});
    this.touchMove = { lx: 0, ly: 0 };
    this.touchLookDelta = { dx: 0, dy: 0 };
    this.touchButtons = 0;
    this._wasLocked = false;
    this._lastWantedCapture = false;
    this._bindEvents();
  }

  _canvasPos(e) {
    const rect = this.canvas.getBoundingClientRect();
    const scaleX = rect.width > 0 ? this.canvas.width / rect.width : 1;
    const scaleY = rect.height > 0 ? this.canvas.height / rect.height : 1;
    return [(e.clientX - rect.left) * scaleX, (e.clientY - rect.top) * scaleY];
  }

  _wantsCapture() {
    if (typeof this.cs16Web?.wantsMouseCapture === 'function') {
      return Boolean(this.cs16Web.wantsMouseCapture());
    }
    return true;
  }

  async lockPointer() {
    this.onGesture();
    if (!this.canvas || typeof this.canvas.requestPointerLock !== 'function') return;
    if (!this._wantsCapture()) return;
    try {
      const maybePromise = this.canvas.requestPointerLock({ unadjustedMovement: true });
      if (maybePromise && typeof maybePromise.catch === 'function') {
        await maybePromise.catch(() => this.canvas.requestPointerLock());
      }
    } catch {
      try {
        this.canvas.requestPointerLock();
      } catch {}
    }
  }

  exitPointerLock() {
    if (document.pointerLockElement === this.canvas && typeof document.exitPointerLock === 'function') {
      try {
        document.exitPointerLock();
      } catch {}
    }
  }

  syncPointerLock(allowAcquire = false) {
    const want = this._wantsCapture();
    const locked = document.pointerLockElement === this.canvas;
    if (!want && locked) {
      this.exitPointerLock();
    } else if (want && !this._lastWantedCapture && allowAcquire && !locked) {
      this.lockPointer();
    }
    this._lastWantedCapture = want;
  }

  toggleFullscreen() {
    this.onGesture();
    if (!document.fullscreenElement) {
      document.documentElement.requestFullscreen?.().catch(() => {});
    } else {
      document.exitFullscreen?.().catch(() => {});
    }
  }

  _bindEvents() {
    document.addEventListener('pointerlockchange', () => {
      const locked = document.pointerLockElement === this.canvas;
      if (this._wasLocked && !locked && this._wantsCapture()) {
        this.cs16Web.onPointerLockLost?.();
      }
      this._wasLocked = locked;
      this._lastWantedCapture = this._wantsCapture();
    });

    this.canvas.addEventListener('contextmenu', (e) => {
      e.preventDefault();
    });

    this.canvas.addEventListener('pointerdown', (e) => {
      this.onGesture();
      if (document.pointerLockElement === this.canvas) {
        e.preventDefault();
        this.cs16Web.onMouseButton?.(e.button, true);
      } else if (this._wantsCapture()) {
        e.preventDefault();
        this.lockPointer();
      } else {
        e.preventDefault();
        const [x, y] = this._canvasPos(e);
        this.cs16Web.onUiPointerButton?.(
          x,
          y,
          e.button,
          true,
          e.ctrlKey,
          e.shiftKey,
          e.altKey,
          e.metaKey
        );
      }
    });

    window.addEventListener('pointerup', (e) => {
      if (document.pointerLockElement === this.canvas) {
        this.cs16Web.onMouseButton?.(e.button, false);
      } else if (!this._wantsCapture()) {
        const [x, y] = this._canvasPos(e);
        this.cs16Web.onUiPointerButton?.(
          x,
          y,
          e.button,
          false,
          e.ctrlKey,
          e.shiftKey,
          e.altKey,
          e.metaKey
        );
      }
      this.syncPointerLock(true);
    });

    window.addEventListener('pointermove', (e) => {
      if (document.pointerLockElement === this.canvas) {
        this.cs16Web.onMouseMove?.(e.movementX || 0, e.movementY || 0);
      } else if (!this._wantsCapture()) {
        const [x, y] = this._canvasPos(e);
        this.cs16Web.onUiPointerMove?.(x, y);
      }
    });

    this.canvas.addEventListener('pointerleave', () => {
      if (document.pointerLockElement !== this.canvas && !this._wantsCapture()) {
        this.cs16Web.onUiPointerGone?.();
      }
    });

    window.addEventListener('keydown', (e) => {
      if (document.activeElement && ['INPUT', 'SELECT', 'TEXTAREA'].includes(document.activeElement.tagName)) {
        return;
      }
      this.onGesture();
      if (e.code === 'F11' && !e.repeat) {
        e.preventDefault();
        this.toggleFullscreen();
        return;
      }
      const wantCapture = this._wantsCapture();
      if (
        e.code === 'Tab' ||
        e.code === 'Backquote' ||
        e.code === 'F1' ||
        e.code === 'F2' ||
        (wantCapture &&
          (e.code === 'Space' ||
            e.code === 'ArrowUp' ||
            e.code === 'ArrowDown' ||
            e.code === 'ArrowLeft' ||
            e.code === 'ArrowRight' ||
            e.code === 'AltLeft' ||
            e.code === 'AltRight' ||
            e.code === 'Slash'))
      ) {
        e.preventDefault();
      }
      this.cs16Web.onKey?.(
        e.code,
        true,
        e.repeat,
        e.key,
        e.ctrlKey,
        e.shiftKey,
        e.altKey,
        e.metaKey
      );
      this.syncPointerLock(true);
    });

    window.addEventListener('keyup', (e) => {
      if (document.activeElement && ['INPUT', 'SELECT', 'TEXTAREA'].includes(document.activeElement.tagName)) {
        return;
      }
      this.cs16Web.onKey?.(
        e.code,
        false,
        false,
        e.key,
        e.ctrlKey,
        e.shiftKey,
        e.altKey,
        e.metaKey
      );
      this.syncPointerLock(false);
    });

    window.addEventListener('paste', (e) => {
      if (document.activeElement && ['INPUT', 'SELECT', 'TEXTAREA'].includes(document.activeElement.tagName)) {
        return;
      }
      if (!this._wantsCapture()) {
        const text = e.clipboardData?.getData('text');
        if (text) {
          this.cs16Web.onUiPaste?.(text);
        }
      }
    });

    this.canvas.addEventListener(
      'wheel',
      (e) => {
        if (document.pointerLockElement === this.canvas) {
          e.preventDefault();
          this.cs16Web.onMouseWheel?.(e.deltaY, e.deltaMode);
        } else if (!this._wantsCapture()) {
          e.preventDefault();
          this.cs16Web.onUiWheel?.(
            e.deltaX,
            e.deltaY,
            e.deltaMode,
            e.ctrlKey,
            e.shiftKey,
            e.altKey,
            e.metaKey
          );
        }
      },
      { passive: false }
    );
  }

  pollGamepadAndTouch() {
    if (typeof navigator.getGamepads === 'function') {
      const pads = navigator.getGamepads();
      const pad = pads && [...pads].find((p) => p && p.connected);
      if (pad) {
        const ax = (i) => (i < pad.axes.length ? pad.axes[i] : 0);
        const btn = (i) => (i < pad.buttons.length && pad.buttons[i].pressed ? 1 : 0);
        const mask =
          (btn(7) ? 1 : 0) |           // RT: fire
          (btn(6) ? (1 << 1) : 0) |    // LT: secondary attack
          (btn(1) ? (1 << 2) : 0) |    // B: duck
          (btn(2) ? (1 << 3) : 0) |    // X: reload
          (btn(3) ? (1 << 4) : 0) |    // Y: use
          (btn(0) ? (1 << 5) : 0);     // A: jump
        this.cs16Web.onGamepad?.(ax(0), ax(1), ax(2), ax(3), mask);
      }
    }

    if (
      this.touchMove.lx !== 0 ||
      this.touchMove.ly !== 0 ||
      this.touchLookDelta.dx !== 0 ||
      this.touchLookDelta.dy !== 0 ||
      this.touchButtons !== 0
    ) {
      this.cs16Web.onTouch?.(
        this.touchMove.lx,
        this.touchMove.ly,
        this.touchLookDelta.dx,
        this.touchLookDelta.dy,
        this.touchButtons
      );
      this.touchLookDelta.dx = 0;
      this.touchLookDelta.dy = 0;
    }
  }
}
