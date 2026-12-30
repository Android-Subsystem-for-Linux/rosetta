export type EnvironmentStatus = 'online' | 'offline' | 'error' | 'pending';

export type AgentHostInfo = {
	hostname?: string;
	os?: string;
	kernelVersion?: string;
	architecture?: string;
	dockerVersion?: string;
	agentVersion?: string;
	publicIp?: string;
	memoryBytes?: number;
	cpus?: number;
};

export type Environment = {
	id: string;
	name: string;
	apiUrl: string;
	status: EnvironmentStatus;
	enabled: boolean;
	agentTransport?: 'grpc' | 'websocket';
	lastAgentTransport?: 'grpc' | 'websocket';
	connected?: boolean;
	connectedAt?: string;
	lastHeartbeat?: string;
	lastSeen?: string;
	agentHost?: AgentHostInfo;
	localDockerEnabled?: boolean;
};

export type EnvironmentStreamEvent = {
	type: string;
	environments?: Environment[];
};
