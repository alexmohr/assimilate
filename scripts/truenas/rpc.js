// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// JSON-RPC 2.0 over a WebSocket, which both the TrueNAS installer and TrueNAS
// itself speak.

/** The installation of TrueNAS is one call that lasts as long as it does. */
const ANSWER_SECONDS = 1800;

class Rpc {
  #socket;
  #lastId = 0;
  #waiting = new Map();

  constructor(socket) {
    this.#socket = socket;
    socket.addEventListener("message", ({ data }) => this.#answered(JSON.parse(data)));
    socket.addEventListener("close", () => {
      for (const { reject } of this.#waiting.values()) reject(new Error("the connection closed"));
      this.#waiting.clear();
    });
  }

  /** Connects within `seconds`: a system that starts may accept and not answer. */
  static async connect(url, seconds = 20) {
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      const late = setTimeout(() => {
        reject(new Error(`no answer from ${url}`));
        socket.close();
      }, seconds * 1000);
      for (const outcome of ["open", "error"]) {
        socket.addEventListener(outcome, () => clearTimeout(late), { once: true });
      }
      socket.addEventListener("open", resolve, { once: true });
      socket.addEventListener("error", () => reject(new Error(`cannot connect to ${url}`)), {
        once: true,
      });
    });
    return new Rpc(socket);
  }

  isOpen() {
    return this.#socket.readyState === WebSocket.OPEN;
  }

  /** Calls a method, and waits for its result no longer than `ANSWER_SECONDS`. */
  call(method, ...params) {
    if (this.#socket.readyState !== WebSocket.OPEN) {
      return Promise.reject(new Error(`${method}: the connection is closed`));
    }
    const id = ++this.#lastId;
    return new Promise((resolve, reject) => {
      const late = setTimeout(() => {
        this.#waiting.delete(id);
        reject(new Error(`${method}: no answer`));
      }, ANSWER_SECONDS * 1000);
      const ended = (settle) => (value) => {
        clearTimeout(late);
        settle(value);
      };
      this.#waiting.set(id, { method, resolve: ended(resolve), reject: ended(reject) });
      this.#socket.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
    });
  }

  close() {
    this.#socket.close();
  }

  /** Notifications, which have no id, are ignored. */
  #answered({ id, result, error }) {
    const call = this.#waiting.get(id);
    if (!call) return;
    this.#waiting.delete(id);
    if (error) call.reject(new Error(`${call.method}: ${JSON.stringify(error).slice(0, 4000)}`));
    else call.resolve(result);
  }
}

module.exports = { Rpc };
