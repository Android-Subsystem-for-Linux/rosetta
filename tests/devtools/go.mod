module github.com/Android-Subsystem-for-Linux/rosetta/tests/devtools

go 1.27.4

require (
	github.com/opencontainers/runtime-spec v1.3.0
	github.com/prometheus/common v0.73.0
	google.golang.org/protobuf v1.36.12
	gvisor.dev/gvisor v0.0.0-20240916094835-a174eb65023f
)

require (
	github.com/hashicorp/go-uuid v1.0.3 // indirect
	github.com/munnerz/goautoneg v0.0.0-20191010083416-a7dc8b61c822 // indirect
	github.com/pandatix/go-abnf v0.5.1 // indirect
	github.com/prometheus/client_model v0.6.3 // indirect
)

replace gvisor.dev/gvisor => ../../3rdparty/gvisor
