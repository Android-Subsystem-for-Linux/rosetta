//go:build linux || android

package powersupply

import (
	"fmt"
	"strconv"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
)

const (
	acSupplyName         = "AC"
	batSupplyName        = "BAT0"
	peripheralNamePrefix = "hid-bat-"
	udevKeyPrefix        = "+power_supply:"
	sysPowerSupplyPath   = "/devices/virtual/power_supply"
)

type nodeKind uint8

const (
	nodeAC nodeKind = iota
	nodeBAT0
	nodePeripheral
)

type supplyNode struct {
	name string
	gen  uint64
	kind nodeKind

	acOnline bool

	status        string
	hasCapacity   bool
	capacity      int64
	health        string
	technology    string
	hasVoltage    bool
	voltageUv     int64
	hasCurrentNow bool
	currentNowUa  int64
	hasCurrentAvg bool
	currentAvgUa  int64
	hasChargeNow  bool
	chargeNowUah  int64
	hasEnergyNow  bool
	energyNowUwh  int64
	hasTemp       bool
	tempDeciC     int64
	hasCycleCount bool
	cycleCount    int64
	hasTimeToFull bool
	timeToFullSec int64

	deviceID       int64
	modelName      string
	vendorID       int64
	productID      int64
	peripheralKind string
}

func clampCapacity(v int64) int64 {
	if v < 0 {
		return 0
	}
	if v > 100 {
		return 100
	}
	return v
}

func normalizeStatus(s string) string {
	switch s {
	case "Charging", "Discharging", "Not charging", "Full", "Unknown":
		return s
	default:
		return "Unknown"
	}
}

func normalizeHealth(s string) string {
	switch s {
	case "Good", "Overheat", "Dead", "Over voltage", "Unspecified failure", "Cold", "Unknown":
		return s
	default:
		return "Unknown"
	}
}

func normalizeTechnology(s string) string {
	switch s {
	case "Li-ion", "Li-poly", "LiFe", "NiMH", "NiCd", "LiMn", "Unknown":
		return s
	default:
		return "Unknown"
	}
}

func normalizePeripheralKind(s string) string {
	switch s {
	case "gamepad", "stylus", "mouse", "touchpad", "keyboard":
		return s
	default:
		return ""
	}
}

func peripheralKindUdevProp(kind string) string {
	switch kind {
	case "gamepad":
		return "ID_INPUT_JOYSTICK"
	case "stylus":
		return "ID_INPUT_TABLET"
	case "mouse":
		return "ID_INPUT_MOUSE"
	case "touchpad":
		return "ID_INPUT_TOUCHPAD"
	case "keyboard":
		return "ID_INPUT_KEYBOARD"
	default:
		return ""
	}
}

// sanitizeModelName strips ASCII control characters while preserving internal spaces.
func sanitizeModelName(s string) string {
	var b strings.Builder
	for _, r := range s {
		if r < 0x20 || r == 0x7f {
			continue
		}
		b.WriteRune(r)
	}
	return strings.TrimSpace(b.String())
}

func capacityLevel(capacity int64, status string) string {
	if status == "Full" || capacity >= 100 {
		return "Full"
	}
	if capacity >= 70 {
		return "High"
	}
	if capacity >= 30 {
		return "Normal"
	}
	if capacity >= 15 {
		return "Low"
	}
	return "Critical"
}

func normalizeBAT0(snap Snapshot) *supplyNode {
	status := normalizeStatus(snap.Status)
	n := &supplyNode{
		name:       batSupplyName,
		kind:       nodeBAT0,
		status:     status,
		health:     normalizeHealth(snap.Health),
		technology: normalizeTechnology(snap.Technology),
	}
	if snap.HasCapacity {
		n.hasCapacity = true
		n.capacity = clampCapacity(snap.Capacity)
	}
	if snap.HasVoltage && snap.VoltageUv > 0 {
		n.hasVoltage = true
		n.voltageUv = snap.VoltageUv
	}
	if snap.HasCurrentNow {
		n.hasCurrentNow = true
		n.currentNowUa = snap.CurrentNowUa
	}
	if snap.HasCurrentAvg {
		n.hasCurrentAvg = true
		n.currentAvgUa = snap.CurrentAvgUa
	}
	if snap.HasChargeNow && snap.ChargeNowUah > 0 {
		n.hasChargeNow = true
		n.chargeNowUah = snap.ChargeNowUah
	}
	if snap.HasEnergyNow && snap.EnergyNowUwh > 0 {
		n.hasEnergyNow = true
		n.energyNowUwh = snap.EnergyNowUwh
	}
	if snap.HasTemp && snap.TempDeciC >= -1000 && snap.TempDeciC <= 2000 {
		n.hasTemp = true
		n.tempDeciC = snap.TempDeciC
	}
	if snap.HasCycleCount && snap.CycleCount >= 0 {
		n.hasCycleCount = true
		n.cycleCount = snap.CycleCount
	}
	if snap.HasTimeToFull && status == "Charging" && snap.TimeToFullSec > 0 {
		n.hasTimeToFull = true
		n.timeToFullSec = snap.TimeToFullSec
	}
	return n
}

func normalizePeripheral(p PeripheralBattery) (*supplyNode, bool) {
	if p.DeviceID <= 0 {
		return nil, false
	}
	n := &supplyNode{
		name:           fmt.Sprintf("%s%d", peripheralNamePrefix, p.DeviceID),
		kind:           nodePeripheral,
		deviceID:       p.DeviceID,
		status:         normalizeStatus(p.Status),
		modelName:      sanitizeModelName(p.Name),
		peripheralKind: normalizePeripheralKind(p.Kind),
	}
	if p.HasCapacity {
		n.hasCapacity = true
		n.capacity = clampCapacity(p.Capacity)
	}
	if p.VendorID > 0 && p.VendorID <= 0xffff {
		n.vendorID = p.VendorID
	}
	if p.ProductID > 0 && p.ProductID <= 0xffff {
		n.productID = p.ProductID
	}
	return n, true
}

func normalizeSnapshot(snap Snapshot) map[string]*supplyNode {
	nodes := make(map[string]*supplyNode, 2+len(snap.Peripherals))
	if snap.HasSystemSupply {
		nodes[acSupplyName] = &supplyNode{
			name:     acSupplyName,
			kind:     nodeAC,
			acOnline: snap.ACOnline,
		}
		if snap.HasBattery {
			nodes[batSupplyName] = normalizeBAT0(snap)
		}
	}
	for _, p := range snap.Peripherals {
		if node, ok := normalizePeripheral(p); ok {
			nodes[node.name] = node
		}
	}
	return nodes
}

func (n *supplyNode) equal(o *supplyNode) bool {
	if n == nil || o == nil {
		return n == o
	}
	a, b := *n, *o
	a.gen, b.gen = 0, 0
	return a == b
}

func (n *supplyNode) keyStateChanged(o *supplyNode) bool {
	if n.kind != o.kind {
		return true
	}
	switch n.kind {
	case nodeAC:
		return n.acOnline != o.acOnline
	case nodeBAT0:
		return n.status != o.status ||
			n.hasCapacity != o.hasCapacity ||
			n.capacity != o.capacity ||
			n.health != o.health ||
			n.technology != o.technology ||
			n.hasCycleCount != o.hasCycleCount ||
			n.cycleCount != o.cycleCount
	default:
		return n.status != o.status ||
			n.hasCapacity != o.hasCapacity ||
			n.capacity != o.capacity ||
			n.modelName != o.modelName ||
			n.peripheralKind != o.peripheralKind ||
			n.vendorID != o.vendorID ||
			n.productID != o.productID
	}
}

func (n *supplyNode) supplyType() string {
	if n.kind == nodeAC {
		return "Mains"
	}
	return "Battery"
}

func (n *supplyNode) scope() string {
	if n.kind == nodePeripheral {
		return "Device"
	}
	return "System"
}

func (n *supplyNode) attrs() [][2]string {
	switch n.kind {
	case nodeAC:
		online := "0"
		if n.acOnline {
			online = "1"
		}
		return [][2]string{
			{"type", "Mains"},
			{"scope", "System"},
			{"online", online},
		}
	case nodeBAT0:
		return n.bat0Attrs()
	default:
		out := [][2]string{
			{"type", "Battery"},
			{"scope", "Device"},
			{"present", "1"},
			{"status", n.status},
		}
		if n.hasCapacity {
			out = append(out, [2]string{"capacity", strconv.FormatInt(n.capacity, 10)})
		}
		if n.modelName != "" {
			out = append(out, [2]string{"model_name", n.modelName})
		}
		return out
	}
}

func (n *supplyNode) bat0Attrs() [][2]string {
	out := make([][2]string, 0, 16)
	out = append(out,
		[2]string{"type", "Battery"},
		[2]string{"scope", "System"},
		[2]string{"present", "1"},
		[2]string{"status", n.status},
		[2]string{"health", n.health},
		[2]string{"technology", n.technology},
	)
	if n.hasCapacity {
		out = append(out,
			[2]string{"capacity", strconv.FormatInt(n.capacity, 10)},
			[2]string{"capacity_level", capacityLevel(n.capacity, n.status)},
		)
	}
	if n.hasVoltage {
		out = append(out, [2]string{"voltage_now", strconv.FormatInt(n.voltageUv, 10)})
	}
	if n.hasCurrentNow {
		out = append(out, [2]string{"current_now", strconv.FormatInt(n.currentNowUa, 10)})
	}
	if n.hasCurrentAvg {
		out = append(out, [2]string{"current_avg", strconv.FormatInt(n.currentAvgUa, 10)})
	}
	if n.hasChargeNow {
		out = append(out, [2]string{"charge_now", strconv.FormatInt(n.chargeNowUah, 10)})
	}
	if n.hasEnergyNow {
		out = append(out, [2]string{"energy_now", strconv.FormatInt(n.energyNowUwh, 10)})
	}
	if n.hasTemp {
		out = append(out, [2]string{"temp", strconv.FormatInt(n.tempDeciC, 10)})
	}
	if n.hasCycleCount {
		out = append(out, [2]string{"cycle_count", strconv.FormatInt(n.cycleCount, 10)})
	}
	if n.hasTimeToFull {
		out = append(out, [2]string{"time_to_full_now", strconv.FormatInt(n.timeToFullSec, 10)})
	}
	return out
}

func (n *supplyNode) ueventExtra() [][2]string {
	attrs := n.attrs()
	out := make([][2]string, 0, len(attrs)+1)
	out = append(out, [2]string{"POWER_SUPPLY_NAME", n.name})
	for _, kv := range attrs {
		out = append(out, [2]string{"POWER_SUPPLY_" + strings.ToUpper(kv[0]), kv[1]})
	}
	return out
}

func (n *supplyNode) formatUeventFile() string {
	var b strings.Builder
	b.WriteString("DEVTYPE=power_supply\n")
	for _, kv := range n.ueventExtra() {
		b.WriteString(kv[0])
		b.WriteByte('=')
		b.WriteString(kv[1])
		b.WriteByte('\n')
	}
	return b.String()
}

func (n *supplyNode) hasAttr(name string) bool {
	if name == "uevent" {
		return true
	}
	for _, kv := range n.attrs() {
		if kv[0] == name {
			return true
		}
	}
	return false
}

func (n *supplyNode) readAttr(name string) (string, bool) {
	if name == "uevent" {
		return n.formatUeventFile(), true
	}
	for _, kv := range n.attrs() {
		if kv[0] == name {
			return kv[1] + "\n", true
		}
	}
	return "", false
}

func udevExtraProps(n *supplyNode) [][2]string {
	if n.kind != nodePeripheral {
		return nil
	}
	props := make([][2]string, 0, 5)
	props = append(props, [2]string{"ID_INPUT", "1"})
	if prop := peripheralKindUdevProp(n.peripheralKind); prop != "" {
		props = append(props, [2]string{prop, "1"})
	}
	if n.vendorID > 0 {
		props = append(props, [2]string{"ID_VENDOR_ID", fmt.Sprintf("%04x", n.vendorID)})
	}
	if n.productID > 0 {
		props = append(props, [2]string{"ID_MODEL_ID", fmt.Sprintf("%04x", n.productID)})
	}
	if sanitized := hostdev.SanitizeUdevValue(n.modelName); sanitized != "" {
		props = append(props, [2]string{"ID_MODEL", sanitized})
	}
	return props
}

func formatUdevData(n *supplyNode) string {
	var b strings.Builder
	b.WriteString("I:1000000\n")
	fmt.Fprintf(&b, "E:POWER_SUPPLY_NAME=%s\n", n.name)
	fmt.Fprintf(&b, "E:POWER_SUPPLY_TYPE=%s\n", n.supplyType())
	fmt.Fprintf(&b, "E:POWER_SUPPLY_SCOPE=%s\n", n.scope())
	for _, kv := range udevExtraProps(n) {
		fmt.Fprintf(&b, "E:%s=%s\n", kv[0], kv[1])
	}
	return b.String()
}
