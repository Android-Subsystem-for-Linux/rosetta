// Package proxy contains the process-local interfaces implemented by Android.
package proxy

// PeripheralBattery describes one host input peripheral with a present battery
// (for example, a Bluetooth gamepad, stylus, mouse, touchpad, or keyboard).
//
//gobind:record
type PeripheralBattery struct {
	// DeviceID is Android InputDevice.getId() (> 0).
	DeviceID int64
	// Name is the sanitized peripheral display name (InputDevice.getName()).
	Name string
	// VendorID is the 16-bit hardware vendor ID (0 when unavailable).
	VendorID int64
	// ProductID is the 16-bit hardware product ID (0 when unavailable).
	ProductID int64
	// Kind classifies the peripheral for udev ID_INPUT_* tagging:
	// "gamepad", "stylus", "mouse", "touchpad", "keyboard", or "".
	Kind string
	// Status is a Linux power_supply status string:
	// "Charging", "Discharging", "Not charging", "Full", or "Unknown".
	Status string
	// HasCapacity indicates whether Capacity holds a valid 0..100 percentage.
	HasCapacity bool
	// Capacity is the battery percentage in [0, 100] when HasCapacity is true.
	Capacity int64
}

// PowerSupplySnapshot captures host system AC/battery state and all attached
// battery-bearing input peripherals pushed from Android to Sentry.
//
//gobind:record
type PowerSupplySnapshot struct {
	// HasSystemSupply indicates whether Android's ACTION_BATTERY_CHANGED sticky
	// broadcast has been observed; when true, /sys/class/power_supply/AC exists.
	HasSystemSupply bool
	// HasBattery indicates whether the system reports a present battery
	// (EXTRA_PRESENT == true); when HasSystemSupply && HasBattery, BAT0 exists
	// with present=1.
	HasBattery bool
	// ACOnline reports whether any external power source is plugged (EXTRA_PLUGGED != 0).
	ACOnline bool
	// Status is a Linux power_supply status string:
	// "Charging", "Discharging", "Not charging", "Full", or "Unknown".
	Status string
	// HasCapacity indicates whether Capacity holds a valid 0..100 percentage.
	HasCapacity bool
	// Capacity is the battery percentage in [0, 100] when HasCapacity is true.
	Capacity int64
	// Health is a Linux power_supply health string:
	// "Good", "Overheat", "Dead", "Over voltage", "Unspecified failure", "Cold", or "Unknown".
	Health string
	// Technology is a normalized Linux power_supply technology string:
	// "Li-ion", "Li-poly", "LiFe", "NiMH", "NiCd", "LiMn", or "Unknown".
	Technology string
	// HasVoltage indicates whether VoltageUv is valid (> 0).
	HasVoltage bool
	// VoltageUv is battery voltage in microvolts (µV).
	VoltageUv int64
	// HasCurrentNow indicates whether CurrentNowUa is valid (signed; negative and 0 allowed).
	HasCurrentNow bool
	// CurrentNowUa is instantaneous battery current in microamperes (µA).
	CurrentNowUa int64
	// HasCurrentAvg indicates whether CurrentAvgUa is valid (signed; negative and 0 allowed).
	HasCurrentAvg bool
	// CurrentAvgUa is average battery current in microamperes (µA).
	CurrentAvgUa int64
	// HasChargeNow indicates whether ChargeNowUah is valid (> 0).
	HasChargeNow bool
	// ChargeNowUah is remaining battery capacity in microampere-hours (µAh).
	ChargeNowUah int64
	// HasEnergyNow indicates whether EnergyNowUwh is valid (> 0).
	HasEnergyNow bool
	// EnergyNowUwh is remaining battery energy in microwatt-hours (µWh).
	EnergyNowUwh int64
	// HasTemp indicates whether TempDeciC is valid (-1000..2000; negative and 0 allowed).
	HasTemp bool
	// TempDeciC is battery temperature in tenths of a degree Celsius (0.1 °C).
	TempDeciC int64
	// HasCycleCount indicates whether CycleCount is valid (>= 0).
	HasCycleCount bool
	// CycleCount is battery charge cycle count.
	CycleCount int64
	// HasTimeToFull indicates whether TimeToFullSec is valid (> 0 and Status == "Charging").
	HasTimeToFull bool
	// TimeToFullSec is estimated seconds until full charge.
	TimeToFullSec int64
	// Peripherals lists attached non-virtual input peripherals with a present battery.
	Peripherals []PeripheralBattery
}
