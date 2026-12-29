// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

// Uses an Assimilate server through its API, as the web interface does.

const { until } = require("./wait.js");

/** The states of a report whose backup still runs. */
const UNFINISHED = new Set(["pending", "started"]);

class Assimilate {
  #url;
  /** Their values by name. */
  #cookies = new Map();

  constructor(url) {
    this.#url = url;
  }

  /** Sends a request and returns the answer's body; throws unless it is a 2xx. */
  async call(method, path, body) {
    const response = await fetch(`${this.#url}/api${path}`, {
      method,
      headers: { "Content-Type": "application/json", Cookie: this.#cookieHeader() },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(300_000),
    });
    const text = await response.text();
    if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${text}`);
    for (const cookie of response.headers.getSetCookie()) {
      const [name, ...value] = cookie.split(";")[0].split("=");
      this.#cookies.set(name, value.join("="));
    }
    return text === "" ? null : JSON.parse(text);
  }

  #cookieHeader() {
    return [...this.#cookies].map(([name, value]) => `${name}=${value}`).join("; ");
  }

  /** The first login after an installation, which has to choose a password. */
  async firstLogin(password) {
    const { user } = await this.call("POST", "/auth/login", {
      username: "admin",
      password: "admin",
    });
    if (!user.must_change_password) throw new Error("the default password may stay in use");
    await this.call("POST", "/auth/change-password", { new_password: password });
    await this.login(password);
  }

  async login(password) {
    await this.call("POST", "/auth/login", { username: "admin", password });
  }

  /** Waits until the server answers, for example after a restart. */
  async answers(seconds) {
    await until(`the server at ${this.#url} answers`, seconds, () => this.call("GET", "/health"));
  }

  async confirmHostKey(host, port) {
    const scan = await this.call("POST", "/ssh/host-keys/scan", { ssh_host: host, ssh_port: port });
    await this.call("POST", "/ssh/host-keys", {
      ssh_host: host,
      ssh_port: port,
      host_key: scan.host_key,
    });
  }

  async agentConnects(hostname, seconds) {
    return until(`the agent ${hostname} connects`, seconds, async () => {
      const agents = await this.call("GET", "/agents");
      return agents.find((agent) => agent.hostname === hostname && agent.is_connected);
    });
  }

  /** Runs a schedule and returns the report of that run. */
  async backUp(hostname, scheduleId, seconds) {
    const reports = async () => this.call("GET", `/schedules/${scheduleId}/reports`);
    const known = new Set((await reports()).reports.map((report) => report.id));
    await this.call("POST", `/schedules/${scheduleId}/run`, {});
    return until(`${hostname} reports its backup`, seconds, async () =>
      (await reports()).reports.find(
        (report) => !known.has(report.id) && !UNFINISHED.has(report.status),
      ),
    );
  }

  /**
   * Sends a request that the server refuses while it is busy with the
   * repository, as it is for a moment after a backup and a sync.
   */
  async whenFree(method, path, seconds) {
    await until(`${method} ${path} is accepted`, seconds, async () => {
      await this.call(method, path);
      return true;
    });
  }

  /** Syncs a repository. The server answers at once, and does it afterwards. */
  async sync(repoId, seconds) {
    await this.whenFree("POST", `/repos/${repoId}/sync`, seconds);
    await until("the sync ends", seconds, async () => {
      const { importing } = await this.call("GET", `/repos/${repoId}`);
      return importing === false;
    });
  }

  async archives(repoId) {
    const archives = await this.call("GET", `/repos/${repoId}/archives`);
    return archives.map((archive) => archive.name).sort();
  }

  /** Has deletions carried out at once, instead of after some days. */
  async deleteWithoutWaiting(repoId, password) {
    const path = `/repos/${repoId}/append-only`;
    const { maintenance } = await this.call("GET", path);
    await this.call("PUT", `${path}/maintenance`, {
      cron_expression: maintenance.cron_expression,
      check_before_prune: maintenance.check_before_prune,
      deletion_delay_days: 0,
      current_password: password,
    });
  }

  /** Runs maintenance and returns how it went. */
  async maintain(repoId, seconds) {
    return this.#nextRun(repoId, seconds, "POST", `/repos/${repoId}/append-only/maintenance/run`);
  }

  /** Deletes an archive and returns how the run went that this starts. */
  async deleteArchive(repoId, name, seconds) {
    const path = `/repos/${repoId}/archives/${encodeURIComponent(name)}`;
    return this.#nextRun(repoId, seconds, "DELETE", path);
  }

  /** Sends a request that starts a run, and returns that run once it is over. */
  async #nextRun(repoId, seconds, method, start) {
    const path = `/repos/${repoId}/append-only`;
    const known = new Set((await this.call("GET", path)).recent_runs.map((run) => run.id));
    await this.call(method, start);
    return until("maintenance finishes", seconds, async () =>
      (await this.call("GET", path)).recent_runs.find(
        (run) => !known.has(run.id) && run.finished_at !== null,
      ),
    );
  }
}

module.exports = { Assimilate };
