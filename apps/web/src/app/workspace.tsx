export type MutateOptions = { deferRefresh?: boolean; refresh?: "all" | "base"; updatePreferences?: boolean };
export type Mutate = (operation: () => Promise<unknown>, success: string, options?: MutateOptions) => Promise<boolean>;
