import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Meta from 'gi://Meta';
import St from 'gi://St';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

const IFACE_XML = `
<node>
  <interface name="org.asl.DisplayBridge">
    <method name="ReportClipboard">
      <arg type="s" direction="in" name="mime_type"/>
      <arg type="ay" direction="in" name="data"/>
    </method>
    <method name="ReportManualImeToggle">
      <arg type="b" direction="in" name="show"/>
    </method>
    <method name="ReportStageSize">
      <arg type="i" direction="in" name="width"/>
      <arg type="i" direction="in" name="height"/>
    </method>
    <signal name="SetClipboard">
      <arg type="s" name="mime_type"/>
      <arg type="ay" name="data"/>
    </signal>
  </interface>
</node>`;

const BridgeProxy = Gio.DBusProxy.makeProxyWrapper(IFACE_XML);
const MAX_CLIPBOARD_BYTES = 128 * 1024;

export default class AslBridgeExtension extends Extension {
    enable() {
        this._suppressingHostSync = false;
        this._suppressTimerId = 0;
        this._lastHostText = '';
        this._proxy = new BridgeProxy(
            Gio.DBus.session,
            'org.asl.DisplayBridge',
            '/org/asl/DisplayBridge',
            () => {},
        );
        this._setClipSignal = this._proxy.connectSignal(
            'SetClipboard',
            (_proxy, _sender, [mimeType, rawBytes]) => {
                if (!mimeType.startsWith('text/'))
                    return;
                const text = new TextDecoder('utf-8').decode(Uint8Array.from(rawBytes));
                this._suppressingHostSync = true;
                this._lastHostText = text;
                St.Clipboard.get_default().set_text(St.ClipboardType.CLIPBOARD, text);
                if (this._suppressTimerId) {
                    GLib.source_remove(this._suppressTimerId);
                    this._suppressTimerId = 0;
                }
                this._suppressTimerId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => {
                    this._suppressTimerId = 0;
                    this._suppressingHostSync = false;
                    return GLib.SOURCE_REMOVE;
                });
            },
        );

        const selection = global.display.get_selection();
        this._ownerChangedId = selection.connect('owner-changed', (_sel, selectionType) => {
            if (selectionType !== Meta.SelectionType.SELECTION_CLIPBOARD)
                return;
            if (this._suppressingHostSync)
                return;
            St.Clipboard.get_default().get_text(St.ClipboardType.CLIPBOARD, (_cb, text) => {
                if (!this._proxy || !text || text === this._lastHostText)
                    return;
                const bytes = new TextEncoder().encode(text);
                if (bytes.length === 0 || bytes.length > MAX_CLIPBOARD_BYTES)
                    return;
                this._proxy.ReportClipboardRemote('text/plain;charset=utf-8', bytes);
            });
        });

        // Suppress GNOME's built-in on-screen keyboard and forward explicit show requests to host.
        this._origKeyboardOpen = Main.keyboard.open;
        Main.keyboard.open = () => {
            if (this._proxy)
                this._proxy.ReportManualImeToggleRemote(true);
        };

        this._lastStageWidth = 0;
        this._lastStageHeight = 0;
        this._reportStageSize();
        this._nameOwnerId = this._proxy.connect('notify::g-name-owner', () => {
            if (this._proxy && this._proxy.g_name_owner) {
                this._lastStageWidth = 0;
                this._lastStageHeight = 0;
                this._reportStageSize();
            }
        });
        this._monitorsChangedId = Main.layoutManager.connect('monitors-changed', () => {
            this._reportStageSize();
        });
        this._stageAllocId = global.stage.connect('notify::allocation', () => {
            this._reportStageSize();
        });
    }

    _reportStageSize() {
        if (!this._proxy)
            return;
        const w = Math.round(global.stage.width);
        const h = Math.round(global.stage.height);
        if (w <= 0 || h <= 0)
            return;
        if (w === this._lastStageWidth && h === this._lastStageHeight)
            return;
        this._lastStageWidth = w;
        this._lastStageHeight = h;
        this._proxy.ReportStageSizeRemote(w, h);
    }

    disable() {
        if (this._stageAllocId) {
            global.stage.disconnect(this._stageAllocId);
            this._stageAllocId = 0;
        }
        if (this._monitorsChangedId) {
            Main.layoutManager.disconnect(this._monitorsChangedId);
            this._monitorsChangedId = 0;
        }
        if (this._suppressTimerId) {
            GLib.source_remove(this._suppressTimerId);
            this._suppressTimerId = 0;
        }
        this._suppressingHostSync = false;
        if (this._origKeyboardOpen) {
            Main.keyboard.open = this._origKeyboardOpen;
            this._origKeyboardOpen = null;
        }
        if (this._ownerChangedId) {
            global.display.get_selection().disconnect(this._ownerChangedId);
            this._ownerChangedId = 0;
        }
        if (this._nameOwnerId && this._proxy) {
            this._proxy.disconnect(this._nameOwnerId);
            this._nameOwnerId = 0;
        }
        if (this._proxy && this._setClipSignal) {
            this._proxy.disconnectSignal(this._setClipSignal);
            this._setClipSignal = 0;
        }
        this._proxy = null;
    }
}
