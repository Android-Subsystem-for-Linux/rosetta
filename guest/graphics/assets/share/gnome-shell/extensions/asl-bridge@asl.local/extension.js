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
    <signal name="SetClipboard">
      <arg type="s" name="mime_type"/>
      <arg type="ay" name="data"/>
    </signal>
  </interface>
</node>`;

const BridgeProxy = Gio.DBusProxy.makeProxyWrapper(IFACE_XML);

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
                if (!text || text === this._lastHostText)
                    return;
                const bytes = new TextEncoder().encode(text);
                this._proxy.ReportClipboardRemote('text/plain;charset=utf-8', bytes);
            });
        });

        // Suppress GNOME's built-in on-screen keyboard and forward explicit show requests to host.
        this._origKeyboardOpen = Main.keyboard.open;
        Main.keyboard.open = () => {
            this._proxy.ReportManualImeToggleRemote(true);
        };
    }

    disable() {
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
        if (this._proxy && this._setClipSignal) {
            this._proxy.disconnectSignal(this._setClipSignal);
            this._setClipSignal = 0;
        }
        this._proxy = null;
    }
}
