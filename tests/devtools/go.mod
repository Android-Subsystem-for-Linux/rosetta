module github.com/Android-Subsystem-for-Linux/rosetta/tests/devtools

go 1.27.5

require (
	github.com/Android-Subsystem-for-Linux/rosetta/tools/device v0.0.0
	github.com/opencontainers/runtime-spec v1.3.0
	github.com/prometheus/common v0.74.0
	google.golang.org/protobuf v1.36.12
	gvisor.dev/gvisor v0.0.0-20240916094835-a174eb65023f
)

require (
	github.com/munnerz/goautoneg v0.0.0-20191010083416-a7dc8b61c822 // indirect
	github.com/pandatix/go-abnf v0.5.5 // indirect
	github.com/prometheus/client_model v0.6.3 // indirect
	go.yaml.in/yaml/v3 v3.0.6 // indirect
)

replace (
	github.com/Android-Subsystem-for-Linux/rosetta/tools/device => ../../tools/device
	gvisor.dev/gvisor => ../../3rdparty/gvisor
)
