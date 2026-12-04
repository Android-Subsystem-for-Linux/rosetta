This directory holds the container's display host Unix sockets served by the host display server:
- gpu: Kumquat virtio-gpu / gfxstream host socket
- control: Display control-plane SEQPACKET Protobuf + shared memfd socket
- input: Non-blocking Linux input_event SEQPACKET socket
