//go:build linux || android

// Package powersupply provides a virtual Linux /sys/class/power_supply
// subsystem driven by host power and peripheral battery snapshots.
package powersupply

import "github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"

// Snapshot aliases proxy.PowerSupplySnapshot directly to avoid duplicate DTOs.
type Snapshot = proxy.PowerSupplySnapshot

// PeripheralBattery aliases proxy.PeripheralBattery directly.
type PeripheralBattery = proxy.PeripheralBattery
