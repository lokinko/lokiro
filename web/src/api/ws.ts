import type { AuditEvent } from "../types";

export type WsConnectionState =
  | "connecting"
  | "connected"
  | "reconnecting"
  | "offline";

export interface EventStreamCallbacks {
  onEvent: (event: AuditEvent) => void;
  onStatusChange: (state: WsConnectionState) => void;
}

export class LokiroEventStream {
  private ws: WebSocket | null = null;
  private reconnectTimer: number | null = null;
  private closed = false;
  private attempt = 0;
  private workspaceId: string;
  private lastSeq: number;
  private readonly callbacks: EventStreamCallbacks;

  constructor(
    workspaceId: string,
    afterSeq: number,
    callbacks: EventStreamCallbacks
  ) {
    this.workspaceId = workspaceId;
    this.lastSeq = afterSeq;
    this.callbacks = callbacks;
  }

  connect(): void {
    this.closed = false;
    this.openSocket();
  }

  updateLastSeq(seq: number): void {
    if (seq > this.lastSeq) {
      this.lastSeq = seq;
    }
  }

  disconnect(): void {
    this.closed = true;
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    if (this.ws) {
      this.ws.onopen = null;
      this.ws.onmessage = null;
      this.ws.onerror = null;
      this.ws.onclose = null;
      this.ws.close();
      this.ws = null;
    }
  }

  private openSocket(): void {
    if (this.closed) return;

    this.callbacks.onStatusChange(
      this.attempt === 0 ? "connecting" : "reconnecting"
    );

    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    const url = `${protocol}//${window.location.host}/ws/events?workspace_id=${encodeURIComponent(
      this.workspaceId
    )}&after_seq=${this.lastSeq}`;

    try {
      const socket = new WebSocket(url);
      this.ws = socket;

      socket.onopen = () => {
        if (this.closed) {
          socket.close();
          return;
        }
        this.attempt = 0;
        this.callbacks.onStatusChange("connected");
      };

      socket.onmessage = (msg) => {
        try {
          const parsed = JSON.parse(String(msg.data)) as AuditEvent;
          if (parsed && typeof parsed.seq === "number" && parsed.event_type) {
            if (parsed.seq > this.lastSeq) {
              this.lastSeq = parsed.seq;
            }
            this.callbacks.onEvent(parsed);
          }
        } catch {
          // Ignore non-JSON keepalive frames
        }
      };

      socket.onerror = () => {
        // Close handler manages reconnect scheduling
      };

      socket.onclose = () => {
        this.ws = null;
        if (this.closed) {
          this.callbacks.onStatusChange("offline");
          return;
        }
        this.scheduleReconnect();
      };
    } catch {
      this.callbacks.onStatusChange("offline");
      this.scheduleReconnect();
    }
  }

  private scheduleReconnect(): void {
    if (this.closed) return;
    this.attempt += 1;
    const delayMs = Math.min(1000 * Math.pow(1.6, Math.min(this.attempt, 6)), 15_000);
    this.callbacks.onStatusChange(this.attempt > 2 ? "offline" : "reconnecting");
    this.reconnectTimer = window.setTimeout(() => {
      this.reconnectTimer = null;
      this.openSocket();
    }, delayMs);
  }
}
