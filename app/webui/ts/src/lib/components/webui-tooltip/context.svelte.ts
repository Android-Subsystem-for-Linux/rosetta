import { createContext } from 'svelte';

export interface WebuiTooltipContext {
	isTouch: boolean;
	interactive: boolean;
	open: boolean;
	setOpen: (value: boolean) => void;
}

export const [getWebuiTooltipContext, setWebuiTooltipContext] = createContext<WebuiTooltipContext>();
