export {};

interface EventListener {
  (evt: Event): void;
}

interface AddEventListenerOptions {
  /** When `true`, the listener is automatically removed when it is first invoked. Default: `false`. */
  once?: boolean;
}

declare global {
  type EventKey = string | symbol;

  interface EventInit {
    bubbles?: boolean;
    cancelable?: boolean;
    composed?: boolean;
  }

  class Event {
    constructor(type: string, init?: EventInit);
    readonly type: string;
    readonly target: EventTarget | null;
    readonly srcElement: EventTarget | null;
    readonly currentTarget: EventTarget | null;
    readonly eventPhase: number;
    readonly bubbles: boolean;
    readonly cancelable: boolean;
    readonly composed: boolean;
    readonly defaultPrevented: boolean;
    readonly returnValue: boolean;
    readonly isTrusted: boolean;
    readonly timeStamp: number;
    cancelBubble: boolean;
    initEvent(type: string, bubbles?: boolean, cancelable?: boolean): void;
    preventDefault(): void;
    stopPropagation(): void;
    stopImmediatePropagation(): void;
    composedPath(): EventTarget[];
  }

  class CustomEvent<D = unknown> extends Event {
    constructor(type: string, init?: EventInit & { detail?: D });
    readonly detail: D | null;
  }

  interface MessageEventInit<T> extends EventInit {
    data?: T;
    origin?: string;
    lastEventId?: string;
    source?: MessagePort | null;
    ports?: readonly MessagePort[];
  }

  class MessageEvent<T = unknown> extends Event {
    constructor(type: string, init?: MessageEventInit<T>);
    readonly data: T;
    readonly origin: string;
    readonly lastEventId: string;
    readonly source: MessagePort | null;
    readonly ports: readonly MessagePort[];
    initMessageEvent<U = null>(
      type: string, bubbles?: boolean, cancelable?: boolean, data?: U,
      origin?: string, lastEventId?: string, source?: MessagePort | null, ports?: readonly MessagePort[]
    ): MessageEvent<U>;
  }

  /**
   * EventTarget is an interface implemented by objects that can
   * receive events and may have listeners for them.
   */
  class EventTarget {
    constructor();

    /**
     * Adds a new handler for the `type` event. Any given `listener` is added only once per `type`.
     *
     * If the `once` option is true, the `listener` is removed after the next time a `type` event is dispatched.
     */
    addEventListener(
      type: EventKey,
      listener: EventListener,
      options?: AddEventListenerOptions
    ): void;

    /** Returns false if the event was canceled. */
    dispatchEvent(event: Event): boolean;

    /** Removes the event listener in target's event listener list with the same type and callback */
    removeEventListener(type: EventKey, listener: EventListener): void;
  }
}
