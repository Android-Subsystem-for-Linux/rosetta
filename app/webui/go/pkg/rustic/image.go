package rustic

const (
	DefaultImage = "ghcr.io/rustic-rs/rustic:v0.12.0"

	CacheVolume = "asl-webui-rustic-cache"

	// SecretsVolumePrefix names the short-lived volumes that hold a run's plain-text secrets.
	SecretsVolumePrefix = "asl-webui-rustic-secrets-"

	secretsDir = "asl-webui-secrets"
)
