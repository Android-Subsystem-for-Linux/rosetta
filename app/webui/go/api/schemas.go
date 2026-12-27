package api

import (
	"encoding/json/jsontext"
	"reflect"

	mobyMount "github.com/moby/moby/api/types/mount"
	mobyNetwork "github.com/moby/moby/api/types/network"
	mobyRegistry "github.com/moby/moby/api/types/registry"
	// Retained only because moby SystemInfo.GenericResources embeds swarm.GenericResource, which collides with types.GenericResource in Huma.
	mobySwarm "github.com/moby/moby/api/types/swarm"
)

type (
	dockerMountDriver                  mobyMount.Driver
	dockerNetworkConfigReference       mobyNetwork.ConfigReference
	dockerRegistryServiceConfig        mobyRegistry.ServiceConfig
	dockerSwarmDiscreteGenericResource mobySwarm.DiscreteGenericResource
	dockerSwarmGenericResource         mobySwarm.GenericResource
)

var schemaTypeAliases = map[reflect.Type]reflect.Type{
	reflect.TypeFor[jsontext.Value]():                    reflect.TypeFor[any](),
	reflect.TypeFor[mobyMount.Driver]():                  reflect.TypeFor[dockerMountDriver](),
	reflect.TypeFor[mobyNetwork.ConfigReference]():       reflect.TypeFor[dockerNetworkConfigReference](),
	reflect.TypeFor[mobyRegistry.ServiceConfig]():        reflect.TypeFor[dockerRegistryServiceConfig](),
	reflect.TypeFor[mobySwarm.DiscreteGenericResource](): reflect.TypeFor[dockerSwarmDiscreteGenericResource](),
	reflect.TypeFor[mobySwarm.GenericResource]():         reflect.TypeFor[dockerSwarmGenericResource](),
}
